package calebxzau.rdi.mc.client.dm

import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import java.net.URI
import java.nio.file.Files
import java.util.concurrent.CopyOnWriteArrayList
import kotlin.test.*

class DmUploadRetryTest {
    @Test
    fun retriesTheSameArchiveOnBusyButStopsOnInvalidWorld() {
        val bodies = CopyOnWriteArrayList<String>()
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val file = Files.createTempFile("dm-initial", ".dmin")
        server.createContext("/hosts") { ex ->
            ex.use {
                bodies.add(ex.requestBody.readBytes().decodeToString())
                val status = when (bodies.size) { 1 -> 503; 2 -> 429; else -> 400 }
                ex.responseHeaders.add("Retry-After", "0")
                val bytes = """{"code":-1,"reason":"InvalidWorld"}""".encodeToByteArray()
                ex.sendResponseHeaders(status, bytes.size.toLong())
                ex.responseBody.write(bytes)
            }
        }
        try {
            server.start()
            Files.writeString(file, "same request")
            val client = DmHttpClient(DmConfig(URI("http://127.0.0.1:${server.address.port}/")),
                DmTicketClient({ _, _ -> Result.success("test") }))
            repeat(2) { assertTrue(client.createWorld(file) { _, _ -> }.isFailure) }
            assertEquals(List(4) { "same request" }, bodies.toList())
        } finally {
            server.stop(0)
            Files.deleteIfExists(file)
        }
    }
}
