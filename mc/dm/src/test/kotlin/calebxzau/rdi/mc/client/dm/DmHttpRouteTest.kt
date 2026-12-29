package calebxzau.rdi.mc.client.dm

import com.sun.net.httpserver.HttpServer
import java.io.IOException
import java.net.InetSocketAddress
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.nio.file.Files
import java.nio.file.FileSystemException
import java.util.concurrent.CancellationException
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotSame
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue

class DmHttpRouteTest {
    private class Endpoint : AutoCloseable {
        private val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val uri = URI("http://127.0.0.1:${server.address.port}/")
        val requests = CopyOnWriteArrayList<String>()
        @Volatile var status = 200
        @Volatile var body = """{"code":0,"data":{"tunnelPort":15567}}"""
        @Volatile var type = "application/json"
        @Volatile var truncateAfter: CountDownLatch? = null

        init {
            server.createContext("/") { exchange ->
                exchange.use {
                    val payload = it.requestBody.readBytes().decodeToString()
                    requests.add("${it.requestMethod} ${it.requestURI} ${it.requestHeaders.getFirst("Authorization")} $payload")
                    it.responseHeaders.add("Content-Type", type)
                    it.responseHeaders.add("Location", "/redirect")
                    val data = body.encodeToByteArray()
                    val truncate = truncateAfter
                    it.sendResponseHeaders(status, data.size.toLong() + if (truncate != null) 1 else 0)
                    it.responseBody.write(data)
                    it.responseBody.flush()
                    truncate?.await(5, TimeUnit.SECONDS)
                }
            }
            server.start()
        }

        override fun close() = server.stop(0)
    }

    private fun endpoints(test: (Endpoint, Endpoint) -> Unit) {
        Endpoint().use { direct -> Endpoint().use { accelerated -> test(direct, accelerated) } }
    }

    // Forge 1.20.1 runs shared tests in launcher-only Local mode. These two-endpoint
    // fixtures exercise Kotlin routing without changing the process-wide network policy.
    private fun routedClient(config: DmConfig) = DmHttpClient(
        config, DmTicketClient({ _, _ -> Result.success("ticket") }), { false }, DmNetwork.Kotlin,
    )

    @Test
    fun candidateRttReusesTheJoinRequestAndDiscardsFailedOverSamples() = endpoints { direct, accelerated ->
        val config = DmConfig(direct.uri, master = accelerated.uri)
        routedClient(config).info().getOrThrow()
        val client = routedClient(config)
        client.measureRttMillis().getOrThrow()
        assertEquals(1, accelerated.requests.size)
        client.measureRttMillis().getOrThrow()
        assertEquals(2, accelerated.requests.size)

        accelerated.status = 502
        client.info().getOrThrow()
        assertEquals(1, direct.requests.size)
        client.measureRttMillis().getOrThrow()
        assertEquals(2, direct.requests.size)
    }

    @Test
    fun candidateRttExpiresAndIgnoresSlowOrFailedRequests() {
        var now = 0L
        val route = DmHttpRoute(URI("http://127.0.0.1/"), null) { now }
        route.timed(50) { now += TimeUnit.MILLISECONDS.toNanos(30) }
        assertEquals(30, route.takeRttMillis())
        route.timed(50) { now += TimeUnit.MILLISECONDS.toNanos(51) }
        assertNull(route.takeRttMillis())
        assertFailsWith<IOException> { route.timed(50) { throw IOException() } }
        assertNull(route.takeRttMillis())
        route.timed(50) { now += TimeUnit.MILLISECONDS.toNanos(20) }
        now += TimeUnit.MINUTES.toNanos(6)
        assertNull(route.takeRttMillis())
    }

    @Test
    fun launchConfigurationSharesHealthOnlyAcrossMatchingAddresses() {
        fun config(master: String) = DmConfig.fromSystemProperty("https://origin.test/", null, master, null).getOrThrow()!!
        val first = config("https://fast.test/")
        assertSame(first.httpRoute, config("https://fast.test").httpRoute)
        assertNotSame(first.httpRoute, config("https://other.test").httpRoute)
        assertNotSame(first.httpRoute, first.copy().httpRoute)
    }

    @Test
    fun onlyGatewayErrorsAndHtmlSwitchTransport() = endpoints { direct, accelerated ->
        for (status in listOf(301, 307, 399, 502, 504, 520, 522, 529)) {
            accelerated.status = status
            val config = DmConfig(direct.uri, master = accelerated.uri)
            routedClient(config).info().getOrThrow()
            assertEquals(direct.uri, config.transport)
        }
        accelerated.type = "text/plain"
        accelerated.body = "\uFEFF  <!DOCTYPE html><html></html>"
        for (status in listOf(200, 413, 503)) {
            accelerated.status = status
            val config = DmConfig(direct.uri, master = accelerated.uri)
            routedClient(config).info().getOrThrow()
            assertEquals(direct.uri, config.transport)
        }
        accelerated.type = "text/html; charset=utf-8"
        accelerated.body = "error"
        accelerated.status = 200
        routedClient(DmConfig(direct.uri, master = accelerated.uri)).info().getOrThrow()
        assertEquals(12, direct.requests.size)
        assertEquals(12, accelerated.requests.size)
    }

    @Test
    fun dmRejectionsStayOnTheSelectedLine() = endpoints { direct, accelerated ->
        val config = DmConfig(direct.uri, master = accelerated.uri)
        val client = routedClient(config)
        for ((status, reason) in listOf(503 to "Busy", 503 to "Recovering", 413 to "UploadTooLarge",
            401 to "Unauthorized", 409 to "Conflict", 429 to "RateLimited", 500 to "Internal")) {
            accelerated.status = status
            accelerated.body = """{"code":-1,"reason":"$reason"}"""
            assertTrue(client.info().isFailure)
            assertEquals(accelerated.uri, config.transport)
        }
        assertTrue(direct.requests.isEmpty())
        assertEquals(7, accelerated.requests.size)
    }

    @Test
    fun downloadsReplayOnlyBeforeConsumptionAndPreserveCredentialsAndBasePath() = endpoints { direct, accelerated ->
        val config = DmConfig(direct.uri.resolve("base/"), master = accelerated.uri)
        val client = routedClient(config)
        val host = newCycle()
        accelerated.status = 200
        accelerated.body = "<html>gateway error</html>"
        direct.body = "frame"
        client.transfer(host, "sync", "query".encodeToByteArray()) {
            assertContentEquals(direct.body.encodeToByteArray(), it.readAllBytes())
        }
        val path = "hosts/$host/world-checkpoint/sync"
        assertEquals(listOf("POST /$path Bearer ticket query"), accelerated.requests)
        assertEquals(listOf("POST /base/$path Bearer ticket query"), direct.requests)
        assertEquals(direct.uri.resolve("base/"), config.transport)
    }

    @Test
    fun interruptedDownloadMarksTheLineWithoutReplayingConsumedBytes() = endpoints { direct, accelerated ->
        val config = DmConfig(direct.uri, master = accelerated.uri)
        val client = routedClient(config)
        val host = newCycle()
        accelerated.body = "frame".repeat(1024)
        assertFailsWith<FileSystemException> {
            client.transfer(host, "entries", byteArrayOf()) { throw FileSystemException("disk") }
        }
        assertEquals(accelerated.uri, config.transport)
        val consumed = CountDownLatch(1)
        accelerated.truncateAfter = consumed
        assertFailsWith<DmTransferRetry.Temporary> {
            client.transfer(host, "entries", byteArrayOf()) {
                assertEquals('f'.code, it.read())
                consumed.countDown()
                it.readAllBytes()
            }
        }
        assertEquals(direct.uri, config.transport)
        assertTrue(direct.requests.isEmpty())
        assertEquals(2, accelerated.requests.size)
    }

    @Test
    fun writesAreNotReplayedByRoutingButSealedCreationKeepsItsOwnRetry() = endpoints { direct, accelerated ->
        val file = Files.createTempFile("dm-route", ".dmin")
        try {
            Files.writeString(file, "archive")
            accelerated.status = 503
            accelerated.type = "text/html"
            accelerated.body = "<html>gateway failure</html>"
            val config = DmConfig(direct.uri, master = accelerated.uri)
            val client = routedClient(config)
            assertIs<IOException>(client.announceLeaving(newCycle(), newCycle()).exceptionOrNull())
            assertEquals(1, accelerated.requests.size)
            assertTrue(direct.requests.isEmpty())
            assertEquals(direct.uri, config.transport)

            direct.status = 400
            direct.body = """{"code":-1,"reason":"InvalidWorld"}"""
            val creation = routedClient(config.copy())
            assertTrue(creation.createWorld(file) { _, _ -> }.isFailure)
            assertEquals("POST /hosts Bearer ticket archive", accelerated.requests.last())
            assertEquals(listOf("POST /hosts Bearer ticket archive"), direct.requests)
        } finally {
            Files.deleteIfExists(file)
        }
    }

    @Test
    fun oneReadProbesAfterFiveMinutesAndFailedProbesWaitFifteen() = endpoints { direct, accelerated ->
        var now = 0L
        val route = DmHttpRoute(direct.uri, accelerated.uri) { now }
        val request = HttpRequest.newBuilder(direct.uri.resolve("info")).build()
        val http = HttpClient.newHttpClient()
        fun send(readOnly: Boolean = true, duringProbe: () -> Unit = {}): URI =
            route.send(request, readOnly, {}) { routed, _ ->
                if (routed.uri() == accelerated.uri.resolve("info")) duringProbe()
                http.send(routed, HttpResponse.BodyHandlers.ofString())
            }.uri()

        accelerated.status = 502
        val origin = direct.uri.resolve("info")
        val fast = accelerated.uri.resolve("info")
        assertEquals(origin, send())
        now = TimeUnit.MINUTES.toNanos(5) - 1
        assertEquals(origin, send())
        now++
        assertEquals(origin, send(readOnly = false))
        assertEquals(origin, send { assertEquals(origin, send()) })
        assertEquals(2, accelerated.requests.size)
        accelerated.status = 200
        now += TimeUnit.MINUTES.toNanos(15) - 1
        assertEquals(origin, send())
        now++
        assertEquals(fast, send())
        assertEquals(accelerated.uri, route.transport)
        assertEquals(fast, send(readOnly = false))
    }

    @Test
    fun staleFailuresCannotUndoRecoveryAndCancellationReleasesTheProbe() = endpoints { direct, accelerated ->
        var now = 0L
        val route = DmHttpRoute(direct.uri, accelerated.uri) { now }
        val request = HttpRequest.newBuilder(direct.uri.resolve("info")).build()
        val http = HttpClient.newHttpClient()
        fun send() = route.send(request, true, {}) { routed, _ -> http.send(routed, HttpResponse.BodyHandlers.ofString()) }
        assertFailsWith<IOException> {
            route.send<String>(request, false, {}) { _, _ ->
                accelerated.status = 504
                send()
                now += TimeUnit.MINUTES.toNanos(5)
                assertFailsWith<CancellationException> {
                    route.send<String>(request, true, {}) { _, _ -> throw CancellationException() }
                }
                accelerated.status = 200
                assertEquals(accelerated.uri.resolve("info"), send().uri())
                throw IOException("old request")
            }
        }
        assertEquals(accelerated.uri, route.transport)
        assertFailsWith<IOException> {
            route.send<String>(request, false, {}) { _, _ -> throw IOException("local failure", FileSystemException("disk")) }
        }
        assertEquals(accelerated.uri, route.transport)
    }
}
