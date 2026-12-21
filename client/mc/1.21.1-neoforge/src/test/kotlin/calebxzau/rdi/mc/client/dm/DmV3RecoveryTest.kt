package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import com.sun.net.httpserver.HttpServer
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtIo
import java.net.InetSocketAddress
import java.net.URI
import java.nio.file.Files
import java.nio.file.Path
import java.util.HexFormat
import java.util.concurrent.atomic.AtomicReference
import kotlin.test.*

class DmV3RecoveryTest {
    private val host = newCycle()
    private val account = newCycle()
    private val previous = newCycle()
    private val next = newCycle()

    @Test
    fun softLimitsOnlyApplyToPrefetch() {
        val mib = 1L shl 20
        fun allowed(mode: Mode, free: Long, used: Long, total: Long) =
            DmWorldCache.hasSpace(mode, free * mib, used * mib, total * mib, 30 * mib, 800 * mib)

        assertTrue(allowed(Mode.Prefetch, 1024, 482, 2018))
        assertFalse(allowed(Mode.Prefetch, 1024, 483, 2018))
        assertFalse(allowed(Mode.Prefetch, 1024, 100, 2019))
        assertTrue(allowed(Mode.Takeover, 830, 600, 3000))
        assertFalse(allowed(Mode.Takeover, 829, 600, 3000))
    }

    @Test
    fun onlyOfficialPrimaryCanRecoverBackupNodeMetadata() = withWorld { cache, _, base, _, _ ->
        fun at(name: String, player: java.util.UUID = account) =
            DmWorldCache(cache.dm.parent.parent, host, DmConfig(URI("https://$name:15566/")), player)
        at("bkrdi.calebxzhou.cn").session.open(base.version())
        assertEquals(base.version(), at("rdi.calebxzhou.cn").session.read().confirmed)
        assertFailsWith<IllegalArgumentException> { at("other.example").session.read() }
        assertFailsWith<IllegalArgumentException> { at("rdi.calebxzhou.cn", newCycle()).session.read() }
    }

    private fun withWorld(run: (DmWorldCache, WorldPool, Manifest, Manifest, Path) -> Unit) {
        val root = Files.createTempDirectory("dm-v3-recovery")
        try {
            val cache = DmWorldCache(root, host, DmConfig(URI("http://127.0.0.1/")), account)
            Files.createDirectories(cache.world)
            val level = cache.world.resolve("level.dat")
            NbtIo.writeCompressed(CompoundTag().apply { put("Data", CompoundTag()) }, level)
            val raw = Files.readAllBytes(level)
            val item = "new".encodeToByteArray()
            val old = mapOf("level.dat" to FileOp.Raw(ObjectRef(raw)))
            val changes = mapOf("data/test" to FileOp.Raw(ObjectRef(item)))
            val base = Manifest(host, 1u, newCycle(), Records(files = old))
            val target = Manifest(host, 2u, newCycle(), Records(files = old + changes))
            cache.access { pool ->
                pool.store.put(Key(Kind.Raw, ObjectRef(raw)), raw)
                pool.publish(base)
                cache.session.open(base.version())
                val delta = Delta(host, base.version(), target.version(), Records(files = changes))
                val body = root.resolve("pending")
                Files.newOutputStream(body).use { out ->
                    Envelope.Upload(UploadInfo(previous, account, 123u, byteArrayOf()), delta)
                        .encode(out, base) { item }.getOrThrow()
                }
                run(cache, pool, base, target, body)
            }
        } finally {
            deleteTree(root)
        }
    }

    private fun stage(cache: DmWorldCache, target: Manifest, file: Path, final: Boolean) {
        val sha = java.security.MessageDigest.getInstance("SHA-1").digest(Files.readAllBytes(file))
        cache.session.stage(file, target.version(), HexFormat.of().formatHex(sha), final)
    }

    @Test
    fun finalSaveTimeoutRebuildsTheWorldAndUsesTheNewTunnel() = withWorld { cache, pool, base, target, body ->
        stage(cache, target, body, final = true)
        val session = cache.session
        session.prepare(pool, base, { assertEquals(DmWorldSession.Choice.CompleteUpload, it); true }, { fail(it) })
        assertEquals("new", Files.readString(cache.world.resolve("data/test")))
        assertEquals(base, pool.current(true))
        assertFalse(pool.store.exists(Key(Kind.Raw, ObjectRef("new".encodeToByteArray()))))
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val received = AtomicReference<Envelope.Upload>()
        server.createContext("/hosts/$host/world-checkpoint/") { ex ->
            ex.use {
                val data = if (ex.requestURI.path.endsWith("/status")) {
                    """{"version":${base.version().json()}}"""
                } else {
                    val digest = HexFormat.of().parseHex(ex.requestHeaders.getFirst("X-DM-Upload-Sha1"))
                    received.set(Envelope.decode(ex.requestBody, StreamType.Upload, base, digest, pool.store::get)
                        { _, _ -> }.getOrThrow() as Envelope.Upload)
                    target.version().json().toString()
                }
                val bytes = """{"code":0,"data":$data}""".encodeToByteArray()
                ex.sendResponseHeaders(200, bytes.size.toLong())
                ex.responseBody.write(bytes)
            }
        }
        server.start()
        try {
            val client = DmHttpClient(DmConfig(URI("http://127.0.0.1:${server.address.port}/")))
            session.submit(pool, client, next, retry = true, clean = false)
            assertEquals(next, received.get().info.session)
            assertEquals(account, received.get().info.player)
            assertEquals(target, pool.current(true))
            assertNull(session.read().upload)
            assertEquals(target.version(), session.read().confirmed)
        } finally {
            server.stop(0)
        }
    }

    @Test
    fun failedSaveAndSupersededLocalWorldGoToRescue() = withWorld { cache, pool, base, target, _ ->
        val session = cache.session
        val rescue = cache.dm.resolve("rescue/$host/world/tag")
        Files.writeString(cache.world.resolve("tag"), "torn")
        session.failed()
        session.prepare(pool, base, { assertEquals(DmWorldSession.Choice.DamagedWorld, it); false }, {})
        assertEquals("torn", Files.readString(rescue))
        assertFalse(Files.exists(cache.world.resolve("tag")))
        Files.writeString(cache.world.resolve("tag"), "stale")
        val item = "new".encodeToByteArray()
        pool.store.put(Key(Kind.Raw, ObjectRef(item)), item)
        pool.publish(target)
        session.prepare(pool, target, { fail("newer authority wins") }, {})
        assertEquals("stale", Files.readString(rescue))
        assertEquals(target.version(), session.read().confirmed)
        assertFails { session.prepare(pool, base, { fail("ahead") }, {}) }
        assertEquals("new", Files.readString(cache.world.resolve("data/test")))
    }

    @Test
    fun interruptedOpeningDoesNotReplaceRescue() = withWorld { cache, pool, base, _, _ ->
        val marker = cache.dm.resolve("rescue/$host/world/tag")
        Files.createDirectories(marker.parent)
        Files.writeString(marker, "keep")
        deleteTree(cache.directory)
        Files.createDirectories(cache.directory.resolve("opening"))
        cache.session.prepare(pool, base, { fail() }, {})
        assertEquals("keep", Files.readString(marker))
        assertEquals(base.version(), cache.session.read().confirmed)
    }

    @Test
    fun recoveryAnswerCannotOverrideAChangedSession() = withWorld { cache, pool, base, _, _ ->
        var locked = false
        assertFailsWith<IllegalStateException> {
            cache.session.prepareWithPrompt({ run ->
                locked = true
                try { run(pool, base) } finally { locked = false }
            }, {
                assertFalse(locked)
                cache.session.failed()
                true
            }, {})
        }
        assertEquals(DmWorldSession.State.FinalSaveFailed, cache.session.read().state)
    }

    @Test
    fun interruptedPeriodicCaptureIsNeverReplayedAcrossSessions() = withWorld { cache, pool, base, target, body ->
        stage(cache, target, body, final = false)
        val session = cache.session
        assertFalse(session.discardPreviousPeriodic(session.read(), previous, previous))
        assertTrue(session.discardPreviousPeriodic(session.read(), next, previous))
        assertNull(session.read().upload)
        assertEquals(base, pool.current(true))
    }
}
