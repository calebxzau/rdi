package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Version
import calebxzau.rdi.mc.dm.DmBridge
import com.google.gson.JsonParser
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive
import org.slf4j.LoggerFactory
import java.io.IOException
import java.net.URI
import java.util.UUID
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import kotlin.random.Random

/** An explicit local trial is guest-only for the lifetime of the game process. */
internal object DmPrefetchMode {
    val requested = System.getProperty("rdi.dm.prefetch") != null
    const val GUEST_ONLY = "预下载试验仅允许加入指定的本地房间"

    fun validate(config: DmConfig, host: UUID) {
        if (!requested) return
        validate(System.getProperty("rdi.dm.prefetch"), DmAutoOpenService.launch?.id, config, host)
    }

    fun validate(mode: String?, launch: UUID?, config: DmConfig, host: UUID) {
        require(mode == "rust" && launch == host && config.master == null && config.gateway == null &&
            config.baseUri.rawPath == "/") { GUEST_ONLY }
        requireLocal(config.baseUri)
    }

    fun requireLocal(origin: URI) {
        require(origin.scheme == "http" && origin.host in setOf("127.0.0.1", "[::1]") &&
            origin.userInfo == null && origin.query == null && origin.fragment == null &&
            (origin.port == -1 || origin.port in 1..65535)) { GUEST_ONLY }
    }
}

/** Runs on the participant worker. The launcher owns the cache and executes one sync per operation. */
internal class DmGuestPrefetch(
    private val bridge: DmBridge,
    private val session: DmBridge.Session,
    private val candidate: UUID,
    private val confirmed: (Version) -> Unit,
    private val sleep: (Long) -> Unit = { seconds ->
        try {
            session.ended.get(seconds, TimeUnit.SECONDS)
        } catch (_: TimeoutException) {
            // The interval elapsed with the same live session.
        }
    },
) {
    private val logger = LoggerFactory.getLogger(DmGuestPrefetch::class.java)
    private var operation: UUID? = null
    private var stopped = false

    @OptIn(kotlin.uuid.ExperimentalUuidApi::class)
    fun run() {
        val binding = session.ready.get(10, TimeUnit.SECONDS)
        check(binding.capabilities == DmBridge.VISITOR_CAPABILITIES) { "启动器未确认访客预下载能力" }
        while (!Thread.currentThread().isInterrupted) {
            val id = UUID.fromString(kotlin.uuid.Uuid.generateV7().toString())
            val start = synchronized(this) {
                if (stopped) return
                operation = id
                bridge.prefetch(session, id, candidate)
            }
            var reply = start.get()
            while (reply.text("state") in setOf("running", "cancelling")) {
                sleep(1)
                val poll = synchronized(this) {
                    if (stopped) return
                    bridge.operation(session, id)
                }
                reply = poll.get()
            }
            synchronized(this) {
                if (stopped) return
                operation = null
            }
            val poll = when (reply.text("state")) {
                "completed" -> {
                    val result = JsonParser.parseString(reply.getValue("result").toString()).asJsonObject
                    val version = result.getAsJsonObject("confirmed").asVersion()
                    val delay = result["poll"].asLong
                    require(delay in 30L..900L) { "预下载轮询间隔无效" }
                    synchronized(this) {
                        if (stopped || session.ended.isDone) return
                        confirmed(version)
                    }
                    delay
                }
                "failed" -> throw IOException(reply.text("error") ?: reply.text("reason") ?: "访客预下载失败")
                else -> throw IOException("访客预下载已取消")
            }
            sleep((poll + Random.nextLong(16)).coerceAtMost(900))
        }
    }

    @Synchronized
    fun cancel() {
        stopped = true
        operation?.let { id ->
            bridge.cancel(session, id).whenComplete { _, error ->
                if (error != null) logger.warn("房间预下载取消请求失败", error)
            }
        }
        operation = null
    }

    private fun JsonObject.text(name: String) = this[name]?.jsonPrimitive?.contentOrNull
}
