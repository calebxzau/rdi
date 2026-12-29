package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.deleteTree
import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import java.net.URI
import java.nio.file.Files
import java.util.concurrent.CancellationException
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DmUploadSpeedCacheTest {
    @Test
    fun onlyConfirmedSubstantialUploadsReplaceTheProbeAcrossRooms() {
        val root = Files.createTempDirectory("dm-upload-speed")
        try {
            val account = newCycle()
            val config = DmConfig(URI("https://example.test/"))
            val room = DmWorldCache(root, newCycle(), config, account)
            var now = 1_000_000L
            val speed = DmUploadSpeedCache(room, { "wifi" }, { now })
            var probes = 0
            fun sample(cache: DmUploadSpeedCache) = cache.resolve({ false }) {
                probes++
                Result.success(123L)
            }.getOrThrow()

            assertEquals(123L, sample(speed))
            speed.record(512 * 1024 - 1, 200_000_000L)
            speed.record(512 * 1024, 99_999_999L)
            assertEquals(123L, sample(speed))
            speed.record(512 * 1024, 100_000_000L)
            assertEquals(5_242_880L, speed.cached())
            val anotherRoom = DmWorldCache(root, newCycle(), config, account)
            now += 86_399_999L
            assertEquals(5_242_880L, sample(DmUploadSpeedCache(anotherRoom, { "wifi" }, { now })))
            assertEquals(1, probes)
            now++
            assertNull(speed.cached())
            assertEquals(123L, sample(speed))
            assertEquals(2, probes)

            sample(DmUploadSpeedCache(room, { "wired" }, { now }))
            sample(DmUploadSpeedCache(room, { "wifi" }, { now }))
            sample(DmUploadSpeedCache(DmWorldCache(root, newCycle(), DmConfig(URI("https://other.test/")), account), { "wifi" }, { now }))
            sample(DmUploadSpeedCache(DmWorldCache(root, newCycle(), config, newCycle()), { "wifi" }, { now }))
            assertEquals(6, probes)
        } finally {
            deleteTree(root)
        }
    }

    @Test
    fun cancelledFailedOrUnidentifiedProbesNeverPopulateTheCache() {
        val root = Files.createTempDirectory("dm-upload-cancelled")
        try {
            val cache = DmWorldCache(root, newCycle(), DmConfig(URI("https://example.test/")), newCycle())
            val speed = DmUploadSpeedCache(cache, { "wifi" })
            val cancelled = AtomicBoolean()
            assertFailsWith<CancellationException> {
                speed.resolve(cancelled::get) {
                    cancelled.set(true)
                    Result.success(1L)
                }.getOrThrow()
            }
            assertTrue(speed.resolve({ false }) { Result.failure(IllegalStateException("failure")) }.isFailure)
            val unavailable = DmUploadSpeedCache(cache, { null })
            assertNull(unavailable.cached())
            assertEquals(2L, unavailable.resolve({ false }) { Result.success(2L) }.getOrThrow())
            var network = "wifi"
            val switched = DmUploadSpeedCache(cache, { network })
            assertTrue(switched.resolve({ false }) {
                network = "wired"
                Result.success(9L)
            }.isFailure)
            assertNull(switched.cached())
            assertEquals(3L, speed.resolve({ false }) { Result.success(3L) }.getOrThrow())
            assertEquals(3L, speed.resolve({ false }) { error("unexpected probe") }.getOrThrow())
        } finally {
            deleteTree(root)
        }
    }

    @Test
    fun probeUsesExactly512KiBAndCancellationStopsLaterRequests() {
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val requests = AtomicInteger()
        val cancelled = AtomicBoolean()
        server.createContext("/speedtest/upload") { exchange ->
            exchange.use {
                val bytes = it.requestBody.readAllBytes().size
                val response = """{"code":0,"data":{"bytes":$bytes}}""".encodeToByteArray()
                requests.set(bytes)
                it.sendResponseHeaders(200, response.size.toLong())
                it.responseBody.write(response)
            }
        }
        server.createContext("/info") { exchange ->
            exchange.use {
                cancelled.set(true)
                val response = """{"code":0,"data":{}}""".encodeToByteArray()
                it.sendResponseHeaders(200, response.size.toLong())
                it.responseBody.write(response)
            }
        }
        server.start()
        try {
            val config = DmConfig(URI("http://127.0.0.1:${server.address.port}/"))
            val client = DmHttpClient(config, DmTicketClient({ _, _ -> Result.success("test") }), cancelled::get)
            assertTrue(client.measureUploadBps().getOrThrow() > 0)
            assertEquals(512 * 1024, requests.get())
            assertFailsWith<CancellationException> { client.measureRttMillis().getOrThrow() }
            assertFailsWith<CancellationException> { client.measureUploadBps().getOrThrow() }
            val metrics = DmCandidateMetrics(null, 1, 1, null, null, null)
            assertFailsWith<CancellationException> { client.reportCandidate(newCycle(), newCycle(), metrics).getOrThrow() }
            assertFailsWith<CancellationException> { client.transfer(newCycle(), "sync", byteArrayOf()) {} }
        } finally {
            server.stop(0)
        }
    }

    @Test
    fun sessionCancellationClosesAResponseThatConsumesInterrupts() {
        val cancelled = AtomicBoolean()
        val begun = CompletableFuture<Unit>()
        val closed = CompletableFuture<Unit>()
        val result = CompletableFuture<Throwable>()
        val blocked = object : java.io.InputStream() {
            override fun read(): Int {
                begun.complete(Unit)
                closed.join()
                return -1
            }

            override fun close() {
                closed.complete(Unit)
            }
        }
        val reader = Thread.startVirtualThread {
            try {
                DmDownloadStream(blocked, cancelled::get).use { it.read() }
                result.completeExceptionally(AssertionError("download should be cancelled"))
            } catch (error: Throwable) {
                result.complete(error)
            }
        }
        try {
            begun.get(5, TimeUnit.SECONDS)
            cancelled.set(true)
            reader.interrupt()
            assertTrue(result.get(5, TimeUnit.SECONDS) is CancellationException)
        } finally {
            closed.complete(Unit)
            reader.interrupt()
        }
    }

    @Test
    fun interruptAloneClosesABlockedResponseWhenTheReadPreservesTheFlag() {
        val gate = Any()
        val begun = CompletableFuture<Unit>()
        val closed = CompletableFuture<Unit>()
        val result = CompletableFuture<Throwable>()
        val blocked = object : java.io.InputStream() {
            override fun read(): Int {
                begun.complete(Unit)
                // Monitor acquisition preserves the interrupt flag while the read is blocked.
                synchronized(gate) { return -1 }
            }

            override fun close() {
                closed.complete(Unit)
            }
        }
        synchronized(gate) {
            val reader = Thread.startVirtualThread {
                try {
                    DmDownloadStream(blocked).use { it.read() }
                    result.completeExceptionally(AssertionError("download should be cancelled"))
                } catch (error: Throwable) {
                    result.complete(error)
                }
            }
            begun.get(5, TimeUnit.SECONDS)
            reader.interrupt()
            closed.get(5, TimeUnit.SECONDS)
        }
        assertTrue(result.get(5, TimeUnit.SECONDS) is CancellationException)
    }
}
