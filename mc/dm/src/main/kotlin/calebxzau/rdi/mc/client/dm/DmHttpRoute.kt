package calebxzau.rdi.mc.client.dm

import java.io.BufferedInputStream
import java.io.IOException
import java.net.URI
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.util.concurrent.TimeUnit

/** One health state for a master pair. Requests hold the generation selected at dispatch. */
internal class DmHttpRoute(
    val origin: URI,
    val master: URI?,
    private val now: () -> Long = System::nanoTime,
) {
    private val accelerated = master?.takeUnless { it == origin }
    private var generation = Any()
    private var retryAt: Long? = null
    private var probing = false
    private var rtt: Rtt? = null

    private data class Rtt(val millis: Int, val measuredAt: Long)

    /** A lightweight request is usable once, while the selected route is still healthy. */
    fun <T> timed(maxMillis: Int, request: () -> T): T {
        val selected = synchronized(this) { generation to transport }
        val started = now()
        val result = request()
        val finished = now()
        val elapsed = finished - started
        synchronized(this) {
            if (selected.first === generation && selected.second == transport &&
                elapsed in 0..TimeUnit.MILLISECONDS.toNanos(maxMillis.toLong())
            ) {
                rtt = Rtt(TimeUnit.NANOSECONDS.toMillis(elapsed).toInt(), finished)
            }
        }
        return result
    }

    @Synchronized
    fun takeRttMillis(): Int? {
        val sample = rtt ?: return null
        rtt = null
        return sample.millis.takeIf { now() - sample.measuredAt in 0 until TimeUnit.MINUTES.toNanos(6) }
    }

    val transport: URI
        @Synchronized get() = if (retryAt == null) accelerated ?: origin else origin

    private class Attempt(val generation: Any, val probe: Boolean)

    @Synchronized
    private fun select(readOnly: Boolean): Attempt? {
        if (accelerated == null) return null
        val deadline = retryAt ?: return Attempt(generation, false)
        if (!readOnly || probing || now() - deadline < 0) return null
        probing = true
        return Attempt(generation, true)
    }

    @Synchronized
    private fun finish(attempt: Attempt, failed: Boolean) {
        if (attempt.generation !== generation || (!failed && !attempt.probe)) return
        retryAt = if (failed) now() + TimeUnit.MINUTES.toNanos(if (attempt.probe) 15 else 5) else null
        probing = false
        rtt = null
        // A successful probe owns its stream until a later failure changes the generation.
        if (failed) generation = Any()
    }

    fun <T> send(
        request: HttpRequest,
        readOnly: Boolean,
        checkActive: () -> Unit,
        send: (HttpRequest, onDisconnect: () -> Unit) -> HttpResponse<T>,
    ): HttpResponse<T> {
        checkActive()
        val attempt = select(readOnly) ?: return send(request) {}
        try {
            val path = origin.relativize(request.uri())
            require(!path.isAbsolute && path.rawAuthority == null) { "DM请求地址无效" }
            val routed = HttpRequest.newBuilder(request) { _, _ -> true }
                .uri(requireNotNull(accelerated).resolve(path)).build()
            val result = send(routed) { finish(attempt, failed = true) }
            if (isRouteFailure(result)) {
                (result.body() as? BufferedInputStream)?.close()
                throw IOException("DM加速线路响应异常（HTTP${result.statusCode()}）")
            }
            finish(attempt, failed = false)
            return result
        } catch (error: IOException) {
            checkActive()
            if (!DmTransferRetry.isTransportFailure(error)) throw error
            finish(attempt, failed = true)
            if (!readOnly) throw error
            logger.warn("DM加速线路异常，切换直连", error)
            return send(request) {}
        } finally {
            // Cancellation or local failure releases the probe without changing the route.
            if (attempt.probe) synchronized(this) {
                if (attempt.generation === generation) probing = false
            }
        }
    }

    private fun isRouteFailure(response: HttpResponse<*>): Boolean {
        when (response.statusCode()) {
            401, 409, 429 -> return false
            in 300..399, 502, 504, in 520..529 -> return true
        }
        val type = response.headers().firstValue("Content-Type").orElse("").substringBefore(';').trim()
        if (type.equals("text/html", true) || type.equals("application/xhtml+xml", true)) return true
        val prefix = when (val body = response.body()) {
            is String -> body.take(256)
            is BufferedInputStream -> {
                try {
                    body.mark(256)
                    val bytes = body.readNBytes(256)
                    body.reset()
                    bytes.decodeToString()
                } catch (error: IOException) {
                    body.close()
                    throw error
                }
            }
            else -> return false
        }
        return prefix.trimStart('\uFEFF').trimStart().startsWith('<')
    }

    private companion object {
        val logger = org.slf4j.LoggerFactory.getLogger(DmHttpRoute::class.java)
    }
}
