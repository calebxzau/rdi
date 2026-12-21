package calebxzhou.rdi.master.service

import calebxzhou.rdi.master.quotaErrors
import io.ktor.server.application.install
import io.ktor.server.plugins.statuspages.StatusPages
import io.ktor.client.request.get
import io.ktor.client.request.head
import io.ktor.client.request.header
import io.ktor.client.statement.bodyAsText
import io.ktor.http.HttpStatusCode
import io.ktor.server.routing.get
import io.ktor.server.routing.head
import io.ktor.server.routing.routing
import io.ktor.server.testing.testApplication
import kotlin.io.path.createTempFile
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull

class ModpackServiceModDownloadTest {
    @Test
    fun onlyProbeAndHeadAreFree() = testApplication {
        val file = createTempFile().toFile()
        val charges = mutableListOf<Long>()
        try {
            file.writeText("abcdef")
            application { install(StatusPages) { quotaErrors() } }
            routing {
                get("/") { call.respondModFile(file) { charges.add(it) } }
                head("/") { call.respondModFile(file) { charges.add(it) } }
                get("/denied") { call.respondModFile(file) { throw DownloadQuotaExceededException(0, "额度不足") } }
            }
            val head = client.head("/")
            assertEquals("6", head.headers["Content-Length"])
            val tag = assertNotNull(head.headers["ETag"])
            assertEquals(HttpStatusCode.Forbidden, client.get("/denied").status)
            suspend fun part(range: String, validator: String = tag) = client.get("/") {
                header("Range", "bytes=$range")
                header("If-Range", validator)
            }
            assertEquals("a", part("0-0").bodyAsText())
            assertEquals(HttpStatusCode.RequestedRangeNotSatisfiable, part("6-").status)
            assertEquals(emptyList(), charges)
            val chunk = part("2-4")
            assertEquals(HttpStatusCode.PartialContent, chunk.status)
            assertEquals("bytes 2-4/6", chunk.headers["Content-Range"])
            assertEquals("cde", chunk.bodyAsText())
            assertEquals("f", part("5-99").bodyAsText())
            assertEquals("abcdef", part("2-4", "old").bodyAsText())
            assertEquals("abcdef", client.get("/").bodyAsText())
            assertEquals(listOf(3L, 1L, 6L, 6L), charges)
        } finally {
            file.delete()
        }
    }
}
