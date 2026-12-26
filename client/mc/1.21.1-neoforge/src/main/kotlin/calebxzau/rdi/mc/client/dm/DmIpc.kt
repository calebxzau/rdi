package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Version
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.ipc.GameIpc
import calebxzau.rdi.mc.ipc.IpcClient
import com.google.gson.JsonArray
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import org.slf4j.LoggerFactory
import java.util.UUID

/** Tracks launcher visibility for the current Kotlin DM flow. */
internal object DmIpc {
    private val logger = LoggerFactory.getLogger(DmIpc::class.java)
    private val bridge = DmBridge(GameIpc::callDm) { message, error -> logger.warn(message, error) }
    private val capabilities = if (DmPrefetchMode.requested) linkedSetOf("join", "prefetch")
        else linkedSetOf("join", "host", "takeover")
    private const val LAYOUT = "1.21.1"

    data class Session(
        val host: UUID, val session: UUID?, val generation: Long, val leaving: Boolean, val state: DmHostService.State,
    )

    enum class Phase { Creating, Opening, Guest, Recovering, RecoveryChoice, Hosting, Failed }

    private data class Scope(
        val session: DmBridge.Session,
        val phase: Phase,
        val hostId: UUID?,
        val confirmed: Version? = null,
        val failure: String? = null,
    )

    private var scope: Scope? = null

    fun hosting() = DmHostService.hosting()

    fun prefetch(session: DmBridge.Session, candidate: UUID) =
        DmGuestPrefetch(bridge, session, candidate, { version -> confirmed(session, version) })

    @Synchronized
    fun health(health: IpcClient.Health) {
        bridge.connection(when (health) {
            IpcClient.Health.CONNECTED -> DmBridge.Connection.Connected
            IpcClient.Health.UNRESPONSIVE -> DmBridge.Connection.Unresponsive
            IpcClient.Health.DISCONNECTED -> DmBridge.Connection.Disconnected
        })
        if (health == IpcClient.Health.DISCONNECTED && DmPrefetchMode.requested) {
            scope?.let { failure(it.session, "启动器通信已断开，访客预下载已停止") }
        }
    }

    @Synchronized
    fun enter(account: UUID, config: DmConfig, host: UUID?, phase: Phase): DmBridge.Session =
        bridge.enter(identity(account, config.baseUri.normalize().toString(), host)).also {
            scope = Scope(it, phase, host)
        }

    @Synchronized
    fun startHosting(cache: DmWorldCache, takeover: DmBridge.Session?, opened: Version): DmBridge.Session {
        val current = scope?.takeIf {
            it.hostId == cache.hostId && it.session.identity.accountId == cache.account &&
                it.session.identity.origin == cache.origin &&
                (it.phase == Phase.Opening || (it.session === takeover && it.phase == Phase.Recovering))
        }
        val session = current?.session ?: bridge.enter(identity(cache.account, cache.origin, cache.hostId))
        scope = Scope(session, Phase.Hosting, cache.hostId, opened)
        return session
    }

    @Synchronized
    fun opening(session: DmBridge.Session, host: UUID, version: Version) {
        scope?.takeIf { it.session === session }?.let {
            scope = it.copy(phase = Phase.Opening, hostId = host, confirmed = version)
        }
    }

    @Synchronized
    fun phase(session: DmBridge.Session, phase: Phase, expected: Phase? = null) {
        scope?.takeIf { it.session === session && (expected == null || it.phase == expected) }
            ?.let { scope = it.copy(phase = phase) }
    }

    @Synchronized
    fun confirmed(session: DmBridge.Session, version: Version) {
        scope?.takeIf { it.session === session }?.let { scope = it.copy(confirmed = version, failure = null) }
    }

    @Synchronized
    fun failure(session: DmBridge.Session, message: String, terminal: Boolean = false) {
        scope?.takeIf { it.session === session }?.let {
            scope = it.copy(phase = if (terminal) Phase.Failed else it.phase, failure = message)
        }
    }

    @Synchronized
    fun leave(session: DmBridge.Session?) {
        if (scope?.session !== session) return
        scope = null
        bridge.leave(session)
    }

    @Synchronized
    fun leaveInactive() {
        scope?.takeIf { it.phase == Phase.Opening || it.phase == Phase.Failed }?.let { leave(it.session) }
    }

    @Synchronized
    fun failOpening(hostId: UUID, message: String) {
        scope?.takeIf { it.phase == Phase.Opening && it.hostId == hostId }
            ?.let { failure(it.session, message, terminal = true) }
    }

    @Synchronized
    fun query(json: String): String {
        val request = JsonParser.parseString(json).asJsonObject
        val current = DmHostService.ipcSession()
        val local = scope
        val binding = bridge.binding(local?.session)
        request["sessionId"]?.let { require(current?.session?.toString() == it.asString) { "房间会话已切换" } }
        request["dmSessionId"]?.let { require(binding?.id?.toString() == it.asString) { "DM会话已切换" } }
        return JsonObject().apply {
            addProperty("hosting", current != null)
            addProperty("writer", "game")
            addProperty("layout", LAYOUT)
            val hostId = current?.host ?: local?.hostId
            if (hostId != null) addProperty("hostId", hostId.toString())
            if (current != null) {
                addProperty("sessionId", current.session?.toString())
                addProperty("generation", current.generation)
                addProperty("leaving", current.leaving)
                addProperty("state", current.state.name)
            } else if (local != null) {
                addProperty("state", local.phase.name)
            }
            if (binding != null) {
                addProperty("dmSessionId", binding.id.toString())
                add("capabilities", JsonArray().apply { binding.capabilities.forEach { add(it) } })
            }
            local?.confirmed?.let { add("confirmed", it.json()) }
            (local?.failure ?: bridge.failure(local?.session))
                ?.let { addProperty("failure", it) }
        }.toString()
    }

    // Runs on the recovery worker while the game holds the offline lease.
    @OptIn(kotlin.uuid.ExperimentalUuidApi::class)
    fun inspect(cache: DmWorldCache, meta: DmWorldSession.Meta, bytes: Long) {
        if (System.getProperty("rdi.ipc.port") == null) return
        val upload = requireNotNull(meta.upload)
        val operation = kotlin.uuid.Uuid.generateV7().toString()
        val request = JsonObject().apply {
            addProperty("operationId", operation)
            addProperty("hostId", cache.hostId.toString())
            addProperty("accountId", cache.account.toString())
            addProperty("origin", cache.origin)
            add("base", meta.confirmed.json())
            add("target", upload.target.json())
            addProperty("bytes", bytes)
            addProperty("sha1", upload.sha)
        }
        try {
            val identity = identity(cache.account, cache.origin, cache.hostId)
            val payload = Json.parseToJsonElement(request.toString()).jsonObject
            val result = bridge.inspect(identity, payload).get()
            val reply = JsonParser.parseString(result.toString()).asJsonObject
            check(reply["operationId"].asString == operation && reply["hostId"].asString == cache.hostId.toString())
            check(reply["verified"].asBoolean && reply["target"] == upload.target.json() && reply["bytes"].asLong == bytes)
            logger.info("Launcher verified frozen DM upload {} for {}", operation, cache.hostId)
        } catch (error: InterruptedException) {
            Thread.currentThread().interrupt()
            throw error
        } catch (error: Exception) {
            logger.warn("Launcher inspection unavailable, retaining local DM recovery checks", error)
        }
    }

    private fun identity(account: UUID, origin: String, host: UUID?) =
        DmBridge.Identity(account, origin, host, LAYOUT, capabilities)

    fun progress(phase: String, sync: String = "unknown", remainingMs: Long = 0) {
        if (System.getProperty("rdi.ipc.port") == null) return
        GameIpc.progress(phase, sync, remainingMs).whenComplete { _, error ->
            if (error != null) logger.warn("Cannot deliver game shutdown progress {}", phase, error)
        }
    }
}
