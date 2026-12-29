package calebxzau.rdi.mc.client.dm

import org.slf4j.LoggerFactory
import java.io.IOException
import java.net.http.HttpResponse
import java.nio.file.FileSystemException
import java.util.concurrent.CancellationException
import javax.net.ssl.SSLHandshakeException
import kotlin.random.Random

/** Retry only transport failures, never local staging, validation or publication failures. */
internal object DmTransferRetry {
    private val logger = LoggerFactory.getLogger(DmTransferRetry::class.java)
    internal class Temporary(message: String, val delayMs: Long? = null, cause: Throwable? = null) :
        IOException(message, cause)

    fun isTransportFailure(error: IOException): Boolean =
        generateSequence<Throwable>(error) { it.cause }.none {
            it is CancellationException || it is InterruptedException || it is FileSystemException || it is SSLHandshakeException
        }

    fun <T> send(request: () -> HttpResponse<T>): HttpResponse<T> {
        val response = try {
            request()
        } catch (e: IOException) {
            if (!isTransportFailure(e) || e is Temporary) throw e
            throw Temporary("存档传输中断", cause = e)
        }
        val status = response.statusCode()
        if (status == 408 || status == 429 || status == 503) {
            val seconds = response.headers().firstValue("Retry-After").orElse("").toLongOrNull()
            if (seconds != null && seconds > 30) return response
            (response.body() as? java.io.InputStream)?.close()
            throw Temporary("存档服务器暂时不可用（HTTP$status）", seconds?.coerceAtLeast(0)?.times(1000))
        }
        return response
    }

    fun <T> run(cancelled: () -> Boolean, submit: (retry: Boolean) -> T): T {
        var attempt = 0
        while (true) {
            if (cancelled() || Thread.currentThread().isInterrupted) throw CancellationException()
            try {
                return submit(attempt > 0)
            } catch (e: Temporary) {
                if (++attempt >= DmWorldSyncTiming.MAX_UPLOAD_ATTEMPTS || cancelled()) throw e
                val delay = (e.delayMs ?: (attempt * 500L)) + Random.nextLong(250)
                logger.warn("Retrying DM transfer in {} ms", delay, e)
                Thread.sleep(delay)
            }
        }
    }
}
