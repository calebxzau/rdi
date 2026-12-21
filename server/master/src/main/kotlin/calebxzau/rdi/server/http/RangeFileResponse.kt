package calebxzau.rdi.server.http

import io.ktor.http.*
import io.ktor.http.content.OutgoingContent
import io.ktor.server.application.ApplicationCall
import io.ktor.server.request.httpMethod
import io.ktor.server.response.header
import io.ktor.server.response.respond
import io.ktor.utils.io.ByteWriteChannel
import io.ktor.utils.io.writeFully
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.RandomAccessFile

private val singleRange = Regex("""bytes=(\d+)-(\d*)""")

/** null means full response, empty means unsatisfiable. */
internal fun requestedRange(header: String?, length: Long): LongRange? {
    val match = singleRange.matchEntire(header?.trim() ?: return null) ?: return null
    val start = match.groupValues[1].toLongOrNull() ?: return LongRange.EMPTY
    val end = minOf(match.groupValues[2].toLongOrNull() ?: Long.MAX_VALUE, length - 1)
    return start..end
}

internal suspend fun ApplicationCall.respondRangeFile(
    length: Long,
    open: suspend () -> RandomAccessFile,
    sha1: String,
    immutable: Boolean = false,
    chargeSingleByte: Boolean = false,
    reserve: suspend (Long) -> Unit,
) {
    val etag = "\"$sha1\""
    val head = request.httpMethod == HttpMethod.Head
    val validator = request.headers[HttpHeaders.IfRange]
    val range = if (head || (validator != null && validator != etag)) null
        else requestedRange(request.headers[HttpHeaders.Range], length)
    response.header(HttpHeaders.AcceptRanges, "bytes")
    response.header(HttpHeaders.ETag, etag)
    if (range != null && range.isEmpty()) {
        response.header(HttpHeaders.ContentRange, "bytes */$length")
        respond(HttpStatusCode.RequestedRangeNotSatisfiable)
        return
    }
    val start = range?.first ?: 0L
    val count = range?.let { it.last - start + 1 } ?: length
    val probe = range == 0L..0L && request.headers[HttpHeaders.Range]?.trim() == "bytes=0-0"
    if (!head && (count > 1 || (count == 1L && chargeSingleByte && !probe))) reserve(count)
    if (immutable) response.header(HttpHeaders.CacheControl, "private, max-age=31536000, immutable")
    if (range != null) response.header(HttpHeaders.ContentRange, "bytes $start-${range.last}/$length")
    if (head) {
        respond(object : OutgoingContent.NoContent() {
            override val status = HttpStatusCode.OK
            override val contentLength = length
            override val contentType = ContentType.Application.OctetStream
        })
        return
    }
    respond(object : OutgoingContent.WriteChannelContent() {
        override val contentLength = count
        override val contentType = ContentType.Application.OctetStream
        override val status = if (range == null) HttpStatusCode.OK else HttpStatusCode.PartialContent

        override suspend fun writeTo(channel: ByteWriteChannel) {
            withContext(Dispatchers.IO) {
                // Ktor can start writing after respond() returns. Own the handle here.
                open().use { source ->
                    source.seek(start)
                    val buffer = ByteArray(64 * 1024)
                    var left = count
                    while (left > 0) {
                        val n = minOf(left, buffer.size.toLong()).toInt()
                        source.readFully(buffer, 0, n)
                        channel.writeFully(buffer, 0, n)
                        left -= n
                    }
                }
            }
        }
    })
}
