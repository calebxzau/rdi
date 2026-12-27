package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Version
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.ipc.GameIpc
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.slf4j.LoggerFactory
import java.util.UUID
import java.util.concurrent.TimeUnit

/** The launcher owns the sockets. Only a binding installed on the game thread may admit guests. */
internal class DmLauncherTunnel(
    private val ipc: DmBridge.Session,
    private val host: UUID,
    private val claim: UUID?,
    private val port: Int,
    private val ready: (UUID, Int, Version) -> Unit,
    private val retry: (String) -> Unit,
    private val failed: (String, Boolean) -> Unit,
) : AutoCloseable {
    private val logger = LoggerFactory.getLogger(DmLauncherTunnel::class.java)
    @Volatile private var closed = false
    @Volatile private var bound: UUID? = null
    private val monitor = Thread.ofVirtual().name("dm-launcher-tunnel").unstarted(::watch)

    fun start() = monitor.start()
    fun isReady(id: UUID) = !closed && !ipc.ended.isDone && bound == id

    private fun watch() {
        try {
            DmIpc.operation(ipc, "dm.tunnel.start", host, buildJsonObject {
                put("targetPort", port)
                claim?.let { put("claimId", it.toString()) }
            })
            var retrying = false
            while (!closed && !ipc.ended.isDone) {
                val status = status(ipc, host, 10_000L)
                if (closed || ipc.ended.isDone) return
                when (status["state"].asString) {
                    "Ready" -> {
                        val id = UUID.fromString(status["sessionId"].asString)
                        if (bound != id) {
                            if (bound != null) {
                                bound = null
                                retry("网关会话已切换")
                            }
                            bound = id
                            retrying = false
                            ready(id, status["gamePort"].asInt, status.getAsJsonObject("confirmed").asVersion())
                        }
                    }
                    "Retry" -> {
                        bound = null
                        if (!retrying) retry(status["reason"].asString)
                        retrying = true
                    }
                    "Starting", "Busy" -> Unit
                    "Terminal" -> {
                        bound = null
                        failed(status["reason"].asString, status["claimRefused"].asBoolean)
                        return
                    }
                    "Final" -> return
                    else -> error("启动器房间隧道已关闭")
                }
                Thread.sleep(250)
            }
        } catch (error: Exception) {
            if (!closed && !ipc.ended.isDone) {
                bound = null
                logger.warn("DM launcher tunnel stopped for {}", host, error)
                failed(error.message ?: "启动器房间隧道已关闭", false)
            }
        }
    }

    /** Called from a worker after the game thread has installed both consumers. */
    fun accept(id: UUID): Boolean {
        if (!isReady(id)) return false
        try {
            DmIpc.operation(ipc, "dm.tunnel.accept", host, buildJsonObject { put("sessionId", id.toString()) })
            return isReady(id)
        } catch (error: Exception) {
            val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
            while (isReady(id)) {
                val remaining = TimeUnit.NANOSECONDS.toMillis(deadline - System.nanoTime())
                if (remaining <= 0) throw error
                val current = status(ipc, host, remaining)
                if (current["state"].asString == "Busy") {
                    Thread.sleep(100)
                    continue
                }
                if (current["state"].asString == "Ready" && current["sessionId"].asString == id.toString()) {
                    throw error
                }
                logger.info("DM gateway session {} was retired before admission", id, error)
                break
            }
            return false
        }
    }

    override fun close() {
        closed = true
        bound = null
        monitor.interrupt()
    }

    companion object {
        fun status(ipc: DmBridge.Session, host: UUID, remainingMs: Long): JsonObject {
            val request = buildJsonObject {
                put("dmSessionId", ipc.id.toString())
                put("hostId", host.toString())
            }
            val result = GameIpc.callDm("dm.tunnel.status", request.toString())
                .get(remainingMs.coerceAtMost(10_000L), TimeUnit.MILLISECONDS)
            return JsonParser.parseString(result).asJsonObject
        }
    }
}
