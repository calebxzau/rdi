package calebxzau.rdi.mc.dm

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import java.io.IOException
import java.util.UUID
import java.util.concurrent.CompletableFuture

/** One DM binding at a time on the existing game connection. The transport must enqueue without waiting. */
internal class DmBridge(
    private val request: (String, String) -> CompletableFuture<String>,
    private val warn: (String, Throwable) -> Unit,
) {
    companion object {
        const val FEATURE = "dm.session.v1"
        val VISITOR_CAPABILITIES = setOf("join", "prefetch")
    }

    enum class Connection { Connected, Unresponsive, Disconnected }

    data class Identity(
        val accountId: UUID,
        val origin: String,
        val hostId: UUID?,
        val layout: String,
        val capabilities: Set<String>,
    )

    class Session internal constructor(val id: UUID, val identity: Identity) {
        internal val ready = CompletableFuture<Binding>()
        internal val ended = CompletableFuture<Unit>()

        internal fun retire() {
            ready.cancel(false)
            ended.cancel(false)
        }
    }

    data class Binding(val id: UUID, val capabilities: Set<String>)

    private var current: Session? = null
    private var attempted: Session? = null
    private var binding: Binding? = null
    private var pending = false
    private var connection = Connection.Disconnected
    private var retryBlocked = false
    private var failure: String? = null

    @Synchronized
    @OptIn(kotlin.uuid.ExperimentalUuidApi::class)
    fun enter(identity: Identity, id: UUID = UUID.fromString(kotlin.uuid.Uuid.generateV7().toString())): Session {
        require(id.version() == 7 && id.variant() == 2)
        return Session(id, identity).also {
            current?.retire()
            current = it
            failure = null
            retryBlocked = false
            reconcile()
        }
    }

    @Synchronized
    fun leave(session: Session?) {
        if (session == null || current !== session) return
        session.retire()
        current = null
        failure = null
        retryBlocked = false
        reconcile()
    }

    @Synchronized
    fun connection(state: Connection) {
        if (connection == state) return
        connection = state
        if (state == Connection.Disconnected) {
            binding = null
            val error = IOException("启动器通信已断开")
            current?.ready?.completeExceptionally(error)
            current?.ended?.completeExceptionally(error)
        }
        if (state == Connection.Connected) {
            retryBlocked = false
            reconcile()
        }
    }

    @Synchronized
    fun binding(session: Session?) = binding?.takeIf { current === session && attempted === session }

    @Synchronized
    fun failure(session: Session?) = failure?.takeIf { current === session }

    @Synchronized
    fun inspect(identity: Identity, body: JsonObject): CompletableFuture<JsonObject> {
        val session = current?.takeIf { it.identity == identity }
        val binding = binding(session)
        val payload = if (binding == null) body else JsonObject(
            body + ("dmSessionId" to JsonPrimitive(binding.id.toString())),
        )
        return call("dm.inspect", payload).thenApply { reply ->
            synchronized(this) {
                if (session != null) check(current === session) { "DM会话已切换" }
                if (binding != null) check(binding(session) == binding) { "DM会话绑定已失效" }
            }
            reply
        }
    }

    fun prefetch(session: Session, operationId: UUID, candidateId: UUID): CompletableFuture<JsonObject> {
        val host = session.identity.hostId
        if (host == null || session.identity.capabilities != VISITOR_CAPABILITIES ||
            binding(session)?.capabilities != VISITOR_CAPABILITIES || session.ended.isDone) {
            return CompletableFuture.failedFuture(IOException("启动器未确认访客预下载能力"))
        }
        return operation("dm.prefetch", session, operationId, buildJsonObject {
            put("hostId", host.toString())
            put("candidateId", candidateId.toString())
        })
    }

    fun operation(session: Session, operationId: UUID) = operation("dm.operation", session, operationId)

    fun cancel(session: Session, operationId: UUID) = operation("dm.cancel", session, operationId)

    @Synchronized
    private fun operation(
        method: String, session: Session, operationId: UUID, arguments: JsonObject? = null,
    ): CompletableFuture<JsonObject> {
        if (connection != Connection.Connected || session.ended.isDone) {
            return CompletableFuture.failedFuture(IOException("DM通信已中断或会话已结束"))
        }
        val binding = binding(session) ?: return CompletableFuture.failedFuture(IOException("DM会话尚未绑定或已结束"))
        return call(method, buildJsonObject {
            put("dmSessionId", binding.id.toString())
            put("operationId", operationId.toString())
            arguments?.forEach { (key, value) -> put(key, value) }
        }).thenApply { reply ->
            require(reply.id("dmSessionId") == binding.id && reply.id("operationId") == operationId) {
                "DM操作响应标识不匹配"
            }
            require(reply["state"]?.jsonPrimitive?.content in setOf("running", "completed", "failed", "cancelling", "cancelled")) {
                "DM操作状态无效"
            }
            synchronized(this) { check(binding(session) == binding) { "DM会话绑定已失效" } }
            reply
        }
    }

    private fun reconcile() {
        if (connection != Connection.Connected || pending || retryBlocked) return
        val previous = attempted
        if (previous != null && previous !== current) {
            pending = true
            binding = null
            call("dm.detach", sessionBody(previous)).thenApply { reply ->
                require(reply.id("dmSessionId") == previous.id && reply["detached"] == JsonPrimitive(true)) {
                    "DM会话解绑响应无效"
                }
            }.whenComplete { _, error ->
                synchronized(this) {
                    pending = false
                    if (error == null) {
                        attempted = null
                        failure = null
                    } else {
                        current?.ready?.completeExceptionally(error)
                        retryBlocked = true
                        failure = "启动器未确认上一DM会话结束"
                        warn("DM会话解绑失败", error)
                    }
                    reconcile()
                }
            }
        } else if (binding == null) {
            current?.let(::attach)
        }
    }

    private fun attach(session: Session) {
        pending = true
        // Track the attempt before sending. A timeout may leave the launcher bound.
        attempted = session
        val identity = session.identity
        val body = buildJsonObject {
            put("dmSessionId", session.id.toString())
            put("accountId", identity.accountId.toString())
            put("origin", identity.origin)
            put("hostId", identity.hostId?.toString())
            put("layout", identity.layout)
            putJsonArray("capabilities") { identity.capabilities.forEach { add(JsonPrimitive(it)) } }
        }
        call("dm.attach", body).thenApply { reply ->
            require(reply.id("dmSessionId") == session.id && reply["writer"] == JsonPrimitive("game") &&
                reply["layout"] == JsonPrimitive(identity.layout)) { "DM会话绑定响应无效" }
            val capabilities = reply.getValue("capabilities").jsonArray.map {
                require(it.jsonPrimitive.isString)
                it.jsonPrimitive.content
            }
            require(capabilities.size == capabilities.toSet().size) { "DM会话能力重复" }
            require(identity.capabilities.containsAll(capabilities)) { "DM会话能力超出游戏提供范围" }
            Binding(session.id, capabilities.toSet())
        }.whenComplete { result, error ->
            synchronized(this) {
                pending = false
                if (current === session && connection != Connection.Disconnected) {
                    binding = result
                    if (error == null) session.ready.complete(result) else session.ready.completeExceptionally(error)
                    retryBlocked = error != null
                    failure = error?.let { "启动器未确认DM会话" }
                }
                if (error != null) warn("DM会话绑定失败", error)
                reconcile()
            }
        }
    }

    private fun call(method: String, body: JsonObject) =
        request(method, body.toString()).thenApply { Json.parseToJsonElement(it).jsonObject }

    private fun sessionBody(session: Session) = buildJsonObject { put("dmSessionId", session.id.toString()) }

    private fun JsonObject.id(name: String): UUID =
        UUID.fromString(requireNotNull(this[name]?.jsonPrimitive?.contentOrNull) { "DM响应缺少${name}" })
}
