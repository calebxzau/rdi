package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.durable
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import org.slf4j.LoggerFactory
import java.net.NetworkInterface
import java.nio.file.Files
import java.security.MessageDigest
import java.util.HexFormat
import java.util.concurrent.CancellationException
import java.util.concurrent.TimeUnit

/** Uploads from any room on the same account, DM endpoint and local network can inform an election. */
internal class DmUploadSpeedCache(
    private val cache: DmWorldCache,
    private val network: () -> String? = ::networkFingerprint,
    private val now: () -> Long = System::currentTimeMillis,
) {
    private val path = cache.dm.resolve("upload-speed-${cache.account}.json")

    /** A later confirmed upload can replace the initial probe while the guest is online. */
    fun cached(): Long? = environmentKey()?.let(::read)

    fun resolve(cancelled: () -> Boolean, probe: () -> Result<Long>): Result<Long> = runCatching {
        fun active() {
            if (cancelled() || Thread.currentThread().isInterrupted) throw CancellationException("DM测速已取消")
        }
        active()
        val environment = environmentKey()
        val cached = environment?.let { read(it) }
        active()
        if (cached != null) return@runCatching cached

        val speed = probe().getOrThrow()
        require(speed > 0) { "DM测速结果无效" }
        active()
        require(environment == environmentKey()) { "DM测速期间网络环境发生变化" }
        if (environment != null) {
            synchronized(lock) {
                active()
                // A real upload may have completed while the probe was in flight.
                read(environment)?.let { return@runCatching it }
                write(environment, speed, ::active)
            }
        }
        active()
        speed
    }

    private fun environmentKey(): String? = runCatching {
        network()?.takeIf { it.isNotBlank() }?.let { digest("${cache.config.transport.normalize()}\n$it") }
    }.onFailure { logger.warn("Cannot identify the DM network environment", it) }.getOrNull()

    private fun read(environment: String): Long? = runCatching {
        if (!Files.isRegularFile(path)) return@runCatching null
        val data = JsonParser.parseString(Files.readString(path)).asJsonObject
        if (data["environment"].asString != environment) return@runCatching null
        val timestamp = data["timestampMs"].asString.toLong()
        val speed = data["bytesPerSecond"].asString.toLong()
        val current = now()
        speed.takeIf { it > 0 && timestamp in 1..current && current - timestamp < TTL_MILLIS }
    }.onFailure { logger.warn("Cannot read DM upload speed cache", it) }.getOrNull()

    private fun write(environment: String, speed: Long, active: () -> Unit) {
        runCatching {
            val data = JsonObject().apply {
                addProperty("environment", environment)
                addProperty("timestampMs", now())
                addProperty("bytesPerSecond", speed)
            }
            durable(path, data.toString().encodeToByteArray(), active)
        }.onFailure { error ->
            if (error is CancellationException) throw error
            logger.warn("Cannot save DM upload speed cache", error)
        }
    }

    internal fun record(bytes: Long, elapsedNanos: Long) {
        if (Thread.currentThread().isInterrupted) return
        if (bytes < 512 * 1024 || elapsedNanos < TimeUnit.MILLISECONDS.toNanos(100)) return
        val environment = environmentKey() ?: return
        val speed = (bytes * 1_000_000_000.0 / elapsedNanos).toLong()
        if (speed <= 0) return
        synchronized(lock) {
            write(environment, speed) {
                if (Thread.currentThread().isInterrupted) throw CancellationException("DM测速已取消")
            }
        }
    }

    companion object {
        private val logger = LoggerFactory.getLogger(DmUploadSpeedCache::class.java)
        private val lock = Any()
        private val TTL_MILLIS = TimeUnit.HOURS.toMillis(24)

        fun recordUpload(cache: DmWorldCache, bytes: Long, elapsedNanos: Long) {
            DmUploadSpeedCache(cache).record(bytes, elapsedNanos)
        }

        private fun networkFingerprint(): String? {
            val interfaces = NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
            val addresses = interfaces.filter { it.isUp && !it.isLoopback }.flatMap { adapter ->
                adapter.inetAddresses.toList().filterNot { it.isLoopbackAddress || it.isLinkLocalAddress }
                    .map { "${adapter.name}:${it.hostAddress}" }
            }
            return addresses.sorted().joinToString("\n").takeIf { it.isNotEmpty() }
        }

        private fun digest(value: String): String =
            HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(value.encodeToByteArray()))
    }
}
