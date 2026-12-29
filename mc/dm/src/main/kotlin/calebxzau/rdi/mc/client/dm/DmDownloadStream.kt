package calebxzau.rdi.mc.client.dm

import java.io.FilterInputStream
import java.io.InputStream
import java.net.SocketTimeoutException
import java.util.concurrent.CancellationException
import java.util.concurrent.TimeUnit

/** HttpRequest.timeout stops covering an ofInputStream response after headers.
 * Time only blocked reads, excluding local object verification and disk writes. */
internal class DmDownloadStream(
    input: InputStream,
    private val cancelled: () -> Boolean = { false },
    private val idleNanos: Long = TimeUnit.SECONDS.toNanos(30),
    private val onDisconnect: () -> Unit = {},
) : FilterInputStream(input) {
    private val reader = Thread.currentThread()
    private fun stopped() = cancelled() || reader.isInterrupted

    @Volatile private var readingSince: Long? = null
    @Volatile private var timedOut = false
    private val watchdog = Thread.startVirtualThread {
        try {
            while (true) {
                Thread.sleep(250)
                val since = readingSince ?: continue
                if (stopped() || System.nanoTime() - since >= idleNanos) {
                    timedOut = true
                    input.close()
                    break
                }
            }
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }

    private inline fun readWithDeadline(block: () -> Int): Int {
        if (stopped()) throw CancellationException("存档下载已取消")
        readingSince = System.nanoTime()
        try {
            return block()
        } catch (e: java.io.IOException) {
            if (!stopped() && !timedOut && DmTransferRetry.isTransportFailure(e)) onDisconnect()
            throw DmTransferRetry.Temporary("存档下载中断", cause = e)
        } finally {
            readingSince = null
            if (stopped()) throw CancellationException("存档下载已取消")
            if (timedOut) {
                onDisconnect()
                throw SocketTimeoutException("存档下载超时")
            }
        }
    }

    override fun read(): Int = readWithDeadline { super.read() }
    override fun read(bytes: ByteArray, offset: Int, length: Int): Int =
        readWithDeadline { super.read(bytes, offset, length) }

    override fun close() {
        watchdog.interrupt()
        super.close()
    }
}
