package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import java.net.URI
import java.nio.file.Files
import java.util.concurrent.CopyOnWriteArrayList
import kotlin.test.*

class DmV3ResumeTest {
    @Test
    fun stalledDownloadIsClosedAndCancelledReadDoesNotWait() {
        val closed = java.util.concurrent.CountDownLatch(1)
        val blocked = object : java.io.InputStream() {
            override fun read(): Int {
                assertTrue(closed.await(3, java.util.concurrent.TimeUnit.SECONDS))
                return -1
            }
            override fun close() = closed.countDown()
        }
        DmDownloadStream(blocked, idleNanos = 1).use {
            assertFailsWith<java.net.SocketTimeoutException> { it.read() }
        }
        DmDownloadStream(blocked, { true }).use {
            assertFailsWith<java.util.concurrent.CancellationException> { it.read() }
        }
    }

    @Test
    fun multiBufferTransfersReportSpeedAndCompleteUploadProgress() {
        val host = newCycle()
        val version = Version(1u, newCycle(), ByteArray(20))
        val root = Files.createTempDirectory("dm-transfer")
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val data = ByteArray(512 * 1024) { it.toByte() }
        server.createContext("/hosts") { ex ->
            ex.use {
                val request = it.requestBody.readAllBytes()
                if (it.requestURI.path == "/hosts") {
                    val body = """{"code":0,"data":{"id":"$host","version":${version.json()}}}""".encodeToByteArray()
                    it.sendResponseHeaders(if (request.contentEquals(data)) 200 else 400, body.size.toLong())
                    it.responseBody.write(body)
                } else {
                    it.sendResponseHeaders(200, data.size.toLong())
                    for (offset in data.indices step 8192) {
                        it.responseBody.write(data, offset, 8192)
                        it.responseBody.flush()
                    }
                }
            }
        }
        server.start()
        try {
            val config = DmConfig(URI("http://127.0.0.1:${server.address.port}/"))
            val client = DmHttpClient(config, DmTicketClient({ _, _ -> Result.success("test") }))
            val speed = client.transfer(host, "sync", byteArrayOf(1)) { assertContentEquals(data, it.readAllBytes()) }
            assertTrue(assertNotNull(speed) > 0L)
            val progress = CopyOnWriteArrayList<Long>()
            val archive = Files.write(root.resolve("initial.dmin"), data)
            val result = client.createWorld(archive) { sent, _ -> progress += sent }.getOrThrow()
            assertEquals(host to version, result)
            assertEquals(data.size.toLong(), progress.last())
            assertTrue(progress.zipWithNext().all { (a, b) -> b > a })
        } finally {
            server.stop(0)
            deleteTree(root)
        }
    }

    @Test
    fun takeoverRetriesTemporaryResponsesButDoesNotReplayLocalFailures() {
        val root = Files.createTempDirectory("dm-takeover-retry")
        val host = newCycle()
        val candidate = newCycle()
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val requests = java.util.concurrent.atomic.AtomicInteger()
        server.createContext("/hosts/$host/world-checkpoint/sync") { ex ->
            ex.use {
                ex.requestBody.readAllBytes()
                if (requests.incrementAndGet() == 1) {
                    ex.responseHeaders.add("Retry-After", "0")
                    ex.sendResponseHeaders(503, -1)
                } else {
                    val response = encoded(4) { Reply.Current.write(this, 1) }
                    ex.sendResponseHeaders(200, response.size.toLong())
                    ex.responseBody.write(response)
                }
            }
        }
        try {
            server.start()
            val config = DmConfig(URI("http://127.0.0.1:${server.address.port}/"))
            val cache = DmWorldCache(root, host, config, newCycle())
            cache.access { it.publish(Manifest(host, 1u, newCycle(), Records())) }
            val client = DmHttpClient(config, DmTicketClient({ _, _ -> Result.success("test") }))
            assertFailsWith<java.nio.file.FileSystemException> {
                cache.sync(client, candidate, Mode.Takeover, { false }) { _, _ ->
                    throw java.nio.file.FileSystemException("disk")
                }
            }
            assertEquals(2, requests.get())
            assertFailsWith<java.util.concurrent.CancellationException> {
                cache.sync(client, candidate, Mode.Takeover, { true })
            }
            assertEquals(2, requests.get())
        } finally {
            server.stop(0)
            deleteTree(root)
        }
    }

    @Test
    fun interruptedWorldReusesVerifiedObjectsWhenTheTargetExpires() {
        val root = Files.createTempDirectory("dm-resume")
        val host = newCycle()
        val candidate = newCycle()
        val data = kotlin.random.Random(1).nextBytes(600000)
        val first = "keep".encodeToByteArray()
        val a = Key(Kind.Raw, ObjectRef(first))
        val b = Key(Kind.Raw, ObjectRef(data))
        val old = Manifest(host, 105u, newCycle(), Records(files = mapOf(
            "a" to FileOp.Raw(a.obj), "b" to FileOp.Raw(b.obj),
        )))
        val newer = old.copy(sequence = 106u, cycle = newCycle())
        val initial = encoded(700000) {
            Reply.World(old.version()).write(this, 180)
            writeWorld(this, old) { if (it == a) first else data }.getOrThrow()
        }
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val log = CopyOnWriteArrayList<String>()
        server.createContext("/hosts/$host/world-checkpoint/") { ex ->
            ex.use {
                val request = ex.requestBody.readAllBytes()
                var status = 200
                val response = if (ex.requestURI.path.endsWith("/sync")) {
                    val req = SyncRequest.decode(request).getOrThrow()
                    log.add(req.cache.name)
                    when (req.cache) {
                        Cache.Empty -> initial.copyOf(initial.size / 2)
                        Cache.Repair -> encoded(2048) {
                            Reply.ManifestBody(newer.version()).write(this, 65535)
                            blob(pack(newer.encode(), 3), MAX_PACKED)
                        }
                        Cache.Ready -> encoded(4) { Reply.Current.write(this, 1) }
                    }
                } else {
                    val req = Entries.decode(request).getOrThrow()
                    log.add("${req.target.sequence} ${req.indices}")
                    if (req.target == old.version()) {
                        status = 410
                        """{"reason":"TargetExpired"}""".encodeToByteArray()
                    } else encoded(700000) { req.respond(this, newer) { data }.getOrThrow() }
                }
                ex.sendResponseHeaders(status, response.size.toLong())
                ex.responseBody.write(response)
            }
        }
        server.start()
        try {
            val config = DmConfig(URI("http://127.0.0.1:${server.address.port}/"))
            val cache = DmWorldCache(root, host, config, newCycle())
            val client = DmHttpClient(config, DmTicketClient({ _, _ -> Result.success("test") }))
            fun poll() = cache.sync(client, candidate, Mode.Prefetch, { false }).poll
            assertFails { poll() }
            cache.access { pool ->
                assertNull(pool.current())
                assertEquals(old, pool.resume())
                assertTrue(pool.store.verify(a))
                assertFalse(pool.store.exists(b))
            }
            assertEquals(900, poll())
            assertEquals(newer.version(), cache.completed())
            assertEquals(30, poll())
            assertEquals(listOf("Empty", "105 [1]", "Repair", "106 [1]", "Ready"), log.toList())
            cache.access { pool -> Files.write(pool.store.path(b), byteArrayOf()) }
            assertEquals(900, poll())
            assertEquals(listOf("Repair", "106 [1]"), log.takeLast(2))
            cache.access { pool ->
                assertEquals(newer, pool.current(true))
                assertNull(pool.resume())
            }
            // Same sequence after a cycle change: only the missing object should be fetched.
            cache.access { pool ->
                pool.publish(newer.copy(cycle = newCycle(), records = Records()))
                pool.stage(newer)
                pool.store.put(a, first)
            }
            assertEquals(30, poll())
            assertEquals(listOf("106 [1]", "Ready"), log.takeLast(2))
            assertEquals(newer.version(), cache.completed())
        } finally {
            server.stop(0)
            deleteTree(root)
        }
    }
}
