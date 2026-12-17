package calebxzau.rdi.mc.client.dm

import com.google.gson.JsonObject
import com.google.gson.JsonParser
import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import java.io.ByteArrayOutputStream
import java.net.InetSocketAddress
import java.net.URI
import java.nio.file.Files
import java.util.UUID
import java.util.concurrent.CopyOnWriteArrayList
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

class DmDownloadMetricsTest {
    private val hostId = UUID.fromString("01a1805e-32ec-7129-ac00-1e7dd4b4d153")
    private val cycleId = UUID.fromString("01a1805e-32ec-7129-ac00-1e7dd4b4d154")
    private val candidateId = UUID.fromString("01a1805e-32ec-7129-ac00-1e7dd4b4d155")
    private val checkpoint = "/hosts/$hostId/world-checkpoint/download"
    private val initial = "/hosts/$hostId/world-init"
    private val report = "/hosts/$hostId/candidates/$candidateId"

    @Test
    fun checkpointSpeedComesFromTheWorldRequest() = checkDownload(initialWorld = false)

    @Test
    fun noCheckpointUsesTheInitialWorldTransfer() = checkDownload(initialWorld = true)

    private fun checkDownload(initialWorld: Boolean) {
        val archive = ByteArrayOutputStream().apply {
            ZipOutputStream(this).use { zip ->
                zip.putNextEntry(ZipEntry("level.dat"))
                zip.write(byteArrayOf(1, 2, 3))
                zip.closeEntry()
            }
        }.toByteArray()
        val paths = CopyOnWriteArrayList<String>()
        val reports = CopyOnWriteArrayList<JsonObject>()
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.createContext("/") { exchange ->
            val path = exchange.requestURI.path
            paths += path
            when {
                path == checkpoint && initialWorld ->
                    exchange.reply("""{"code":-1,"data":{"reason":"NoCheckpoint"}}""".toByteArray())
                path == checkpoint || path == initial -> {
                    if (path == checkpoint) {
                        exchange.responseHeaders.add("X-DM-Checkpoint-Sequence", "7")
                        exchange.responseHeaders.add("X-DM-Checkpoint-Cycle", cycleId.toString())
                    }
                    exchange.reply(archive, "application/zip")
                }
                path == report -> {
                    reports += exchange.requestBody.bufferedReader().use { JsonParser.parseReader(it).asJsonObject }
                    exchange.reply("""{"code":0}""".toByteArray())
                }
                else -> exchange.reply("""{"code":-1}""".toByteArray())
            }
        }
        val directory = Files.createTempDirectory("dm-download-metrics-")
        try {
            server.start()
            val client = DmHttpClient(
                DmConfig(URI("http://127.0.0.1:${server.address.port}/")),
                DmTicketClient(fetch = { _, _ -> Result.success("test-ticket") }),
            )
            val cache = DmWorldCache(directory, hostId)
            val download = cache.downloadAndReplace(client) { false }.getOrThrow()
            assertTrue(cache.isPrepared)
            assertEquals(if (initialWorld) null else DmCheckpointDownload(7, cycleId), download.checkpoint)
            val bps = assertNotNull(download.downloadBps)
            assertTrue(bps > 0)
            val metrics = DmCandidateMetrics(1000, 8L shl 30, 8, 40, bps, 500_000)
            client.reportCandidate(hostId, candidateId, metrics).getOrThrow()
            client.reportCandidate(hostId, candidateId, metrics.copy(downloadBps = null)).getOrThrow()
            assertEquals(bps, reports.first()["downloadBps"].asLong)
            assertFalse(reports.last().has("downloadBps"))
            assertEquals(500_000L, reports.last()["uploadBps"].asLong)
            assertEquals(40, reports.last()["rttMs"].asInt)
            val downloads = if (initialWorld) listOf(checkpoint, initial) else listOf(checkpoint)
            assertEquals(downloads + listOf(report, report), paths.toList())
        } finally {
            server.stop(0)
            DmWorldInitArchive.deleteRecursively(directory)
        }
    }

    private fun HttpExchange.reply(bytes: ByteArray, type: String = "application/json") {
        responseHeaders.add("Content-Type", type)
        sendResponseHeaders(200, bytes.size.toLong())
        responseBody.use { it.write(bytes) }
    }
}
