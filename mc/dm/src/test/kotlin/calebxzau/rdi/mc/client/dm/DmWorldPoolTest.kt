package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import java.io.RandomAccessFile
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardOpenOption.*
import java.util.UUID
import java.net.URI
import java.nio.file.Path
import kotlin.test.*

class DmWorldPoolTest {
    private val host = newCycle()
    private val keyBytes = byteArrayOf(11, 12, 13)
    private val key = Key(Kind.Raw, ObjectRef(keyBytes))
    private fun manifest(seq: UInt = 1u) = Manifest(host, seq, newCycle(), Records(files = mapOf(
        "empty" to FileOp.Raw(ObjectRef(byteArrayOf())), "level.dat" to FileOp.Raw(key.obj),
    )))

    private fun sandbox(test: (Path) -> Unit) {
        val dir = Files.createTempDirectory("dm-world-v3")
        try { test(dir) } finally { deleteTree(dir) }
    }

    @Test
    fun tornCacheRetainsGoodObjectsAndInlineEmpty() = sandbox { root ->
        val m = manifest()
        val p = WorldPool(root, host) {}
        p.stage(m)
        assertEquals(m, WorldPool(root, host) {}.resume())
        assertEquals(listOf(1), p.missing(m))
        p.store.put(key, keyBytes)
        p.publish(m)
        assertNull(p.resume())
        assertEquals(m, p.current(true))
        assertFalse(Files.exists(p.store.path(Key(Kind.Raw, ObjectRef(byteArrayOf())))))
        val ptr = root.resolve("current.bin")
        val bytes = Files.readAllBytes(ptr)
        bytes[bytes.lastIndex] = (bytes.last() + 1).toByte()
        Files.write(ptr, bytes)
        assertNull(p.current())
        assertTrue(p.repairing())
        assertTrue(p.store.exists(key))
        p.publish(m)
        Files.write(p.store.path(key), byteArrayOf())
        assertNull(p.current())
        assertEquals(listOf(1), p.missing(m))
        assertFalse(p.store.exists(key))
        p.store.put(key, keyBytes)
        p.publish(m)
        Files.write(p.store.path(key), byteArrayOf(3, 4))
        assertNull(p.current(true))
        assertFalse(p.store.exists(key))
    }

    @Test
    fun versionIsOnlyAdvancedAfterEveryObjectAndLockIsExclusive() = sandbox { root ->
        val cache = DmWorldCache(root, host, DmConfig(URI("http://127.0.0.1/")), newCycle())
        val m = manifest()
        cache.access { p ->
            p.store.put(key, keyBytes)
            p.publish(m)
            val newer = manifest(2u).copy(records = Records(files = mapOf("level.dat" to FileOp.Raw(ObjectRef(byteArrayOf(1))))))
            p.stage(newer)
            assertFails { p.publish(newer) }
            assertEquals(m, p.current())
        }
        FileChannel.open(cache.root.resolve("lock"), WRITE).use { channel ->
            channel.lock().use { assertFails { cache.completed() } }
        }
        assertEquals(m.version(), cache.completed())
    }

    @Test
    fun takeoverWaitsForInterruptedWriterAndOrdinaryReadersDoNotCancelIt() = sandbox { root ->
        val started = java.util.concurrent.CountDownLatch(1)
        val cache = DmWorldCache(root, host, DmConfig(URI("http://127.0.0.1/")), newCycle())
        val base = manifest()
        java.util.concurrent.Executors.newVirtualThreadPerTaskExecutor().use { executor ->
            val task = executor.submit {
                cache.access { pool ->
                    pool.store.put(key, keyBytes)
                    pool.publish(base)
                    started.countDown()
                    assertFailsWith<InterruptedException> { Thread.sleep(5000) }
                }
            }
            assertTrue(started.await(5, java.util.concurrent.TimeUnit.SECONDS))
            assertFailsWith<java.io.IOException> { cache.completed() }
            assertFailsWith<java.util.concurrent.CancellationException> {
                cache.access(replace = true, cancelled = { true }) { fail() }
            }
            assertFalse(task.isDone)
            assertEquals(base.version(), cache.access(replace = true) { it.current()?.version() })
            task.get()
        }
    }

    @Test
    fun mcaIsUnfragmentedAndOversizeUsesExternalZstd() = sandbox { root ->
        val pool = FileObjects(root.resolve("pool"))
        val large = kotlin.random.Random(1).nextBytes(1070000)
        val g = Group("DIM-1", -1, 2, 0)
        val smallKey = Key(Kind.Terrain, key.obj)
        val bigKey = Key(Kind.Terrain, ObjectRef(large))
        pool.put(key, keyBytes)
        pool.put(smallKey, keyBytes)
        pool.put(bigKey, large)
        val slots = mapOf(0 to Chunk.Put(key.obj, 10u), 1023 to Chunk.Put(bigKey.obj, 11u))
        val m = manifest().let { it.copy(records = it.records.copy(groups = mapOf(g to slots))) }
        val dest = root.resolve("world")
        materialize(m, dest, pool)
        RandomAccessFile(dest.resolve(g.region()).toFile(), "r").use { r ->
            assertEquals(4 * 4096L, r.length())
            assertEquals(513, r.readInt())
            r.seek(4092)
            assertEquals(769, r.readInt())
            r.seek(8192 + 4)
            assertEquals(8, r.readUnsignedByte())
            r.seek(3 * 4096)
            assertEquals(1, r.readInt())
            assertEquals(136, r.readUnsignedByte())
        }
        val outside = Files.readAllBytes(dest.resolve("DIM-1/region/c.-1.95.mcc"))
        assertContentEquals(pool.payload(bigKey), outside)
        assertContentEquals(large, unpackFull(outside, large.size))
        assertEquals(0, Files.size(dest.resolve("empty")))
    }

    @Test
    fun originalWorldCopyPreservesDistantRegionsAndLeavesIdentityBehind() = sandbox { root ->
        val source = root.resolve("saves/base")
        val copy = root.resolve("copy")
        Files.createDirectories(source.resolve("region"))
        Files.createDirectories(source.resolve("rdi"))
        Files.write(source.resolve("region/r.99.42.mca"), keyBytes)
        Files.createFile(source.resolve("session.lock"))
        Files.createFile(source.resolve("rdi/host.json"))
        DmHostCreationService.copyOriginal(source, copy) {}
        assertContentEquals(keyBytes, Files.readAllBytes(copy.resolve("region/r.99.42.mca")))
        assertFalse(Files.exists(copy.resolve("rdi/host.json")))
        assertFalse(Files.exists(copy.resolve("session.lock")))
        assertTrue(Files.exists(source.resolve("session.lock")))
        assertTrue(Files.exists(source.resolve("rdi/host.json")))
    }

    @Test
    fun newSessionRewritesOnlyTheSessionIdAndChecksum() = sandbox { root ->
        val base = manifest()
        val target = manifest(2u)
        val info = UploadInfo(newCycle(), newCycle(), 10u, byteArrayOf())
        val delta = Delta(host, base.version(), target.version(), Records())
        val body = root.resolve("original")
        val replay = root.resolve("replay")
        val previous = Files.newOutputStream(body).use { out ->
            Envelope.Upload(info, delta).encode(out, base) { error("unexpected key") }.getOrThrow()
        }
        val session = newCycle()
        val digest = java.util.HexFormat.of().parseHex(DmWorldSession.reseal(body, replay, session))
        assertFalse(previous.contentEquals(digest))
        assertContentEquals(Files.readAllBytes(body).drop(37), Files.readAllBytes(replay).drop(37))
        val verified = Files.newInputStream(replay).use {
            Envelope.decode(it, StreamType.Upload, base, digest, { keyBytes }) { _, _ -> }.getOrThrow()
        } as Envelope.Upload
        assertEquals(session, verified.info.session)
        assertEquals(target, verified.delta.applyTo(base).getOrThrow())
    }

    @Test
    fun rawCompressionIsWireOnly() = sandbox { root ->
        val raw = ByteArray(8192) { 42 }
        val key = Key(Kind.Raw, ObjectRef(raw))
        val m = manifest().copy(records = Records(files = mapOf("level.dat" to FileOp.Raw(key.obj))))
        val entries = Entries(m.version(), listOf(0))
        val response = java.io.ByteArrayOutputStream()
        entries.respond(response, m) { raw }.getOrThrow()
        val bytes = response.toByteArray()
        assertEquals(1, bytes[2].toInt())
        assertTrue(bytes.size < raw.size)
        val store = FileObjects(root) {}
        entries.receiveFrames(bytes.inputStream(), m) { k, data, frame ->
            assertNull(frame)
            store.put(k, data, frame)
        }.getOrThrow()
        assertContentEquals(raw, store.payload(key))
        for (small in listOf(byteArrayOf(), byteArrayOf(1, 2, 3))) {
            val (codec, data) = full(Key(Kind.Raw, ObjectRef(small)), small)
            assertEquals(0, codec)
            assertContentEquals(small, data)
        }
    }

    @Test
    fun dictionaryUploadRequiresMatchingVerifiedBaseAndSmallerFrame() = sandbox { root ->
        val old = ByteArray(4096) { (it * it / 13 + it * 3).toByte() }
        val changed = old.copyOf().apply { this[200] = (this[200].toInt() xor 1).toByte() }
        val pool = WorldPool(root, host) {}
        val prior = Key(Kind.Nbt, ObjectRef(old))
        pool.store.put(prior, old)
        val base = Manifest(host, 1u, newCycle(), Records(files = mapOf("level.dat" to FileOp.Nbt(prior.obj))))
        val info = UploadInfo(newCycle(), newCycle(), 10u, byteArrayOf())
        fun upload(raw: ByteArray, dictionary: Lookup?): Pair<Int, Boolean> {
            val target = Manifest(host, 2u, newCycle(), Records(files = mapOf("level.dat" to FileOp.Nbt(ObjectRef(raw)))))
            val delta = Delta(host, base.version(), target.version(), target.records)
            val out = java.io.ByteArrayOutputStream()
            val sha = Envelope.Upload(info, delta).encode(out, base, dictionary) { raw }.getOrThrow()
            val decoded = Envelope.decodeFrames(out.toByteArray().inputStream(), StreamType.Upload, base, sha, pool.store::get) { k, data, frame ->
                assertContentEquals(raw, data)
                if (raw === changed && dictionary != null) assertNull(frame)
                pool.store.put(k, data, frame)
                assertContentEquals(raw, unpackFull(pool.store.payload(k), raw.size))
            }.getOrThrow() as Envelope.Upload
            assertEquals(target, decoded.delta.applyTo(base).getOrThrow())
            return out.size() to decoded.usesDictionary
        }
        val (legacy, disabled) = upload(changed, null)
        val (compressed, enabled) = upload(changed, pool.store::get)
        assertFalse(disabled)
        assertTrue(enabled)
        assertTrue(compressed < legacy)
        assertFalse(upload(byteArrayOf(1), pool.store::get).second)
        assertFails { upload(changed) { byteArrayOf(1) } }
    }
}
