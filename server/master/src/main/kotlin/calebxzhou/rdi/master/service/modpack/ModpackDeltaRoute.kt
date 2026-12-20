package calebxzhou.rdi.master.service.modpack

import calebxzau.rdi.common.model.ModpackClientDeltaRequest
import calebxzau.rdi.server.http.respondRangeFile
import calebxzhou.rdi.common.archive.TarZstArchiveWriter
import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.master.service.DownloadQuotaService
import calebxzhou.rdi.master.service.modpack.ModpackQueryService.modpackGuardContext
import io.ktor.http.*
import io.ktor.http.content.OutgoingContent
import io.ktor.server.application.ApplicationCall
import io.ktor.server.request.receiveChannel
import io.ktor.server.response.header
import io.ktor.server.response.respond
import io.ktor.utils.io.ByteWriteChannel
import io.ktor.utils.io.readBuffer
import io.ktor.utils.io.writeFully
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import kotlinx.io.readByteArray
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import java.io.*
import java.nio.file.Files
import kotlin.uuid.ExperimentalUuidApi
import kotlin.uuid.Uuid

private const val MAX_BODY = 512 * 1024
private const val MAX_RAW = 16L * 1024 * 1024
private val packaging = Semaphore(16)

internal suspend fun ApplicationCall.sendClientBlob() {
    val ctx = modpackGuardContext()
    val hash = parameters["sha1"].orEmpty()
    if (!ModpackClientBlobStore.hashPattern.matches(hash)) return respond(HttpStatusCode.NotFound)
    val file = ModpackClientBlobStore.shared.resolveOrMaterialize(ctx.version, listOf(hash))?.get(hash)
        ?: return respond(HttpStatusCode.NotFound)
    respondRangeFile(file.length(), { RandomAccessFile(file, "r") }, hash, immutable = true) { count ->
        DownloadQuotaService.reserve(ctx.player._id, count)
    }
}

internal fun deltaHashes(bytes: ByteArray): List<String> {
    if (bytes.size > MAX_BODY) throw RequestError("请求体过大")
    val raw = try {
        Json.decodeFromString<ModpackClientDeltaRequest>(bytes.decodeToString()).sha1s
    } catch (_: SerializationException) {
        throw RequestError("文件列表格式无效")
    }
    if (raw.size !in 1..8000) throw RequestError("请求文件数量无效")
    val hashes = raw.map { it.lowercase() }.distinct()
    if (hashes.size > 4000 || hashes.any { !ModpackClientBlobStore.hashPattern.matches(it) })
        throw RequestError("文件列表无效")
    return hashes
}

/** Closing the compressor seals the output. Dispose separately after Ktor has consumed it. */
internal class DeltaBuffer(private val tmp: File) : OutputStream() {
    private var memory: ByteArrayOutputStream? = ByteArrayOutputStream()
    private var output: OutputStream = requireNotNull(memory)
    var spill: File? = null
        private set
    var size = 0L
        private set

    override fun write(value: Int) = write(byteArrayOf(value.toByte()), 0, 1)

    @OptIn(ExperimentalUuidApi::class)
    override fun write(bytes: ByteArray, off: Int, len: Int) {
        if (memory != null && size + len > 4 * 1024 * 1024) {
            Files.createDirectories(tmp.toPath())
            val file = tmp.resolve("delta-${Uuid.generateV7()}.tar.zst")
            spill = file
            output = file.outputStream().buffered()
            requireNotNull(memory).writeTo(output)
            memory = null
        }
        output.write(bytes, off, len)
        size += len
    }

    override fun close() = output.close()

    fun dispose() {
        try {
            close()
        } finally {
            spill?.let { Files.deleteIfExists(it.toPath()) }
        }
    }

    fun pack(files: Map<String, File>) {
        TarZstArchiveWriter(this).use { tar ->
            // Fractional mtimes generate PAX entries, forbidden in the raw delta format.
            files.toSortedMap().forEach { (hash, file) ->
                file.inputStream().buffered().use { tar.addFileStreaming(hash, it, file.length(), 0L) }
            }
        }
    }

    fun responseBody() = object : OutgoingContent.WriteChannelContent() {
        override val contentLength = size
        override val contentType = ContentType("application", "zstd")
        override suspend fun writeTo(channel: ByteWriteChannel) {
            try {
                withContext(Dispatchers.IO) {
                    val file = spill
                    if (file == null) channel.writeFully(requireNotNull(memory).toByteArray())
                    else file.inputStream().use { input ->
                        val buffer = ByteArray(64 * 1024)
                        while (true) {
                            val n = input.read(buffer)
                            if (n < 0) break
                            channel.writeFully(buffer, 0, n)
                        }
                    }
                }
            } finally {
                dispose()
            }
        }
    }
}

internal suspend fun ApplicationCall.sendClientDelta() {
    val ctx = modpackGuardContext()
    if ((request.headers[HttpHeaders.ContentLength]?.toLongOrNull() ?: 0) > MAX_BODY)
        return respond(HttpStatusCode.PayloadTooLarge)
    val bytes = receiveChannel().readBuffer(MAX_BODY + 1L).readByteArray()
    if (bytes.size > MAX_BODY) return respond(HttpStatusCode.PayloadTooLarge)
    val hashes = try {
        deltaHashes(bytes)
    } catch (_: RequestError) {
        return respond(HttpStatusCode.BadRequest)
    }
    val store = ModpackClientBlobStore.shared
    packaging.withPermit {
        val files = try {
            store.resolveOrMaterialize(ctx.version, hashes, MAX_RAW)
        } catch (_: RequestError) {
            return respond(HttpStatusCode.BadRequest)
        } ?: return respond(HttpStatusCode.NotFound)
        val buffer = DeltaBuffer(store.tmp)
        try {
            withContext(Dispatchers.IO) { buffer.pack(files) }
            DownloadQuotaService.reserve(ctx.player._id, buffer.size)
            response.header("X-Delta-Blob-Count", files.size.toString())
            respond(buffer.responseBody())
        } catch (error: Throwable) {
            buffer.dispose()
            throw error
        }
    }
}
