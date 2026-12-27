package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import calebxzau.rdi.mc.dm.DmBridge
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import java.net.URI
import java.nio.file.Files
import java.nio.file.Path
import java.util.HexFormat
import java.util.UUID
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DmLauncherCaptureTest {
    private val host = newCycle()
    private val gateway = newCycle()
    private val account = newCycle()
    private val config = DmConfig(URI("http://127.0.0.1:15566/"))
    private val session = DmBridge.Session(newCycle(), DmBridge.Identity(
        account, config.baseUri.toString(), host, "1.21.1", DmBridge.WRITER_CAPABILITIES,
    ))
    private val level = byteArrayOf(10, 0, 0, 10, 0, 4, 68, 97, 116, 97, 0, 0)
    private val base = Manifest(host, 1u, newCycle(), Records(files = mapOf("level.dat" to FileOp.Nbt(ObjectRef(level)))))
    private val next = base.copy(sequence = 2u, cycle = newCycle())
    private val confirmed = Json.parseToJsonElement(next.version().json().toString())

    @Test
    fun pendingReceiptForcesRecaptureBeforeAnyFrozenWrites() = temporary { game ->
        val methods = mutableListOf<String>()
        val cache = DmWorldCache(game, host, config, account)
        val capture = DmLauncherCapture(session, game, cache, base.version(), gateway, null, {}) { _, method, id, fields, _ ->
            methods += method
            assertEquals(host, id)
            assertEquals(gateway.toString(), fields.getValue("sessionId").jsonPrimitive.content)
            assertEquals(base.version().json().toString(), fields.getValue("base").toString())
            buildJsonObject { put("confirmed", confirmed) }
        }
        capture.use { assertEquals(next.version(), it.begin()) }
        assertEquals(listOf("dm.capture.begin"), methods)
        assertTrue(Files.list(game).use { it.count() } == 0L)
    }

    @Test
    fun lostBeginReplyAbortsOnlyThatCapture() = temporary { game ->
        val methods = mutableListOf<String>()
        var id: String? = null
        val capture = DmLauncherCapture(session, game, null, null, null, null, {}) { _, method, _, fields, _ ->
            methods += method
            val captureId = fields.getValue("captureId").jsonPrimitive.content
            if (method == "dm.capture.begin") {
                id = captureId
                throw java.io.IOException("lost reply")
            }
            assertEquals(id, captureId)
            JsonObject(emptyMap())
        }
        val error = assertFailsWith<java.io.IOException> { capture.use { it.begin() } }
        assertEquals("lost reply", error.message)
        assertEquals(listOf("dm.capture.begin", "dm.capture.abort"), methods)
    }

    @Test
    fun failedBatchAbortsAndDoesNotSealOrReleaseUnacknowledgedPayload() = temporary { game ->
        val incoming = Files.createDirectory(game.resolve("dm-incoming-test"))
        val methods = mutableListOf<String>()
        val capture = DmLauncherCapture(session, game, null, null, null, null, {}) { _, method, id, fields, _ ->
            methods += method
            assertNull(id)
            when (method) {
                "dm.capture.begin" -> {
                    assertEquals(JsonNull, fields["base"])
                    assertEquals(JsonNull, fields["sessionId"])
                    buildJsonObject { put("incoming", incoming.toString()) }
                }
                "dm.capture.batch" -> buildJsonObject { put("sequence", 99) }
                "dm.capture.abort" -> JsonObject(emptyMap())
                else -> error("unexpected method")
            }
        }
        assertFailsWith<IllegalStateException> {
            capture.use {
                assertNull(it.begin())
                send(game, it)
            }
        }
        assertEquals(listOf("dm.capture.begin", "dm.capture.batch", "dm.capture.abort"), methods)
        assertTrue(Files.isRegularFile(incoming.resolve("0.ready")))
        assertTrue(Files.isRegularFile(incoming.resolve("0.bin")))
        assertFalse(Files.exists(incoming.resolve("seal.json")))
    }

    @Test
    fun finalSealUsesTheOriginalDeadlineAndOnlyAfterBatchRelease() = temporary { game ->
        val incoming = Files.createDirectory(game.resolve("dm-incoming-test"))
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(20)
        val methods = mutableListOf<String>()
        var captureId: String? = null
        val cache = DmWorldCache(game, host, config, account)
        val pool = WorldPool(cache.root, host) {}
        pool.store.put(Key(Kind.Nbt, ObjectRef(level)), level)
        pool.publish(base)
        val capture = DmLauncherCapture(session, game, cache, base.version(), gateway, deadline, {}) { _, method, id, fields, timeout ->
            methods += method
            assertEquals(host, id)
            val operation = fields.getValue("captureId").jsonPrimitive.content
            if (captureId == null) captureId = operation
            assertEquals(captureId, operation)
            assertEquals(7, UUID.fromString(operation).version())
            assertTrue(timeout in 1..20_000)
            when (method) {
                "dm.capture.begin" -> buildJsonObject { put("incoming", incoming.toString()) }
                "dm.capture.batch" -> {
                    assertTrue(Files.isRegularFile(incoming.resolve("0.ready")))
                    assertEquals(0, fields.getValue("sequence").jsonPrimitive.int)
                    buildJsonObject { put("sequence", 0) }
                }
                "dm.capture.seal" -> {
                    assertFalse(Files.exists(incoming.resolve("0.bin")))
                    assertFalse(Files.exists(incoming.resolve("0.ready")))
                    assertTrue(Files.isRegularFile(incoming.resolve("seal.json")))
                    assertEquals("{}", Files.readString(incoming.resolve("meta.json")))
                    assertTrue(fields.getValue("remainingMs").jsonPrimitive.long in timeout..20_000)
                    buildJsonObject {
                        put("hostId", host.toString())
                        put("confirmed", confirmed)
                    }
                }
                else -> error("unexpected method")
            }
        }
        capture.use {
            assertNull(it.begin())
            assertEquals(DmReceipt(host, next.version()), send(game, it))
        }
        assertEquals(listOf("dm.capture.begin", "dm.capture.batch", "dm.capture.seal"), methods)
    }

    @Test
    fun readingTheConfirmedManifestNeverCleansOrRepairsThePool() = temporary { game ->
        val cache = DmWorldCache(game, host, config, account)
        val pool = WorldPool(cache.root, host) {}
        pool.store.put(Key(Kind.Nbt, ObjectRef(level)), level)
        pool.publish(base)
        val pending = cache.root.resolve("objects/.tmp/preserved")
        Files.writeString(pending, "do not remove")
        val pointer = cache.root.resolve("current.bin")
        assertEquals(base, readLauncherBase(cache, base.version()))
        assertFailsWith<IllegalArgumentException> { readLauncherBase(cache, next.version()) }
        assertEquals("do not remove", Files.readString(pending))
        assertTrue(Files.isRegularFile(pointer))
        assertFalse(Files.exists(cache.root.resolve("repair")))
    }

    private fun send(game: Path, capture: DmLauncherCapture): DmReceipt {
        val staged = Files.createDirectory(game.resolve("staged"))
        val bytes = java.io.ByteArrayOutputStream().also { out ->
            java.util.zip.GZIPOutputStream(out).use { it.write(level) }
        }.toByteArray()
        Files.write(staged.resolve("level.dat"), bytes)
        val hash = HexFormat.of().formatHex(java.security.MessageDigest.getInstance("SHA-1").digest(bytes))
        val world = DmWorldDataCapture.Capture(
            listOf(DmWorldFileEntry("level.dat", bytes.size.toLong(), hash)), emptyList(), bytes.size.toLong(), 1,
        )
        return capture.transfer(staged, world, DmCapturedRegions(), "{}".encodeToByteArray(), 1700000000000L)
    }

    private fun temporary(block: (Path) -> Unit) {
        val path = Files.createTempDirectory("dm-launcher-capture")
        try {
            block(path)
        } finally {
            deleteTree(path)
        }
    }
}
