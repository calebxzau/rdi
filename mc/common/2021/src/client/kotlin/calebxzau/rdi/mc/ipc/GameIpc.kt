package calebxzau.rdi.mc.ipc

import calebxzau.mc.common2021.RdiWindow
import calebxzau.mc.common2021.readWindowIcon
import calebxzhou.rdi.mc.client.mcp.McpGameInterface
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.ipc.IpcClient.Reply
import calebxzau.rdi.mc.ipc.IpcMeta.Codec
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.network.chat.Component
import org.slf4j.LoggerFactory
import java.io.IOException
import java.time.Duration
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

object GameIpc {
    private const val TICKET_FEATURE = "dm.ticket.v1"
    private val logger = LoggerFactory.getLogger("rdi-ipc")
    private val stopping = AtomicBoolean()
    private var hosting: () -> Boolean = { false }
    @Volatile private var client: IpcClient? = null
    @Volatile private var finalReceipt: CompletableFuture<Void>? = null
    @Volatile private var operations: Set<String> = emptySet()
    @Volatile private var loaded = false
    private var readySent = false
    private var lastState: String? = null
    private var lastHosting = false
    private var dmQuery: ((String) -> String)? = null
    private var lastDmStatus: String? = null
    private var lastDmPollNanos: Long? = null

    fun start(
        game: McpGameInterface,
        loader: String,
        hosting: () -> Boolean = { false },
        query: ((String) -> String)? = null,
        dmHealth: ((IpcClient.Health) -> Unit)? = null,
    ) {
        if (System.getProperty("rdi.ipc.port") == null) return
        this.hosting = hosting
        dmQuery = query
        val version = game.gameVersion()
        val offered = mutableSetOf("lifecycle.v1", "game.v1", "window.v1", "screenshot.v1")
        if (query != null) offered.add("dm.v1")
        if (query != null && dmHealth != null) {
            offered.add(DmBridge.FEATURE)
            offered.add(TICKET_FEATURE)
        }
        val hello = buildJsonObject {
            put("instanceId", System.getProperty("rdi.ipc.instance"))
            put("pid", ProcessHandle.current().pid())
            put("mcVersion", version)
            put("loader", loader)
            put("coreVersion", "5-mc-client-$version-$loader")
            putJsonArray("features") { offered.forEach { add(JsonPrimitive(it)) } }
        }
        val handler = GameHandler(game, query, dmHealth)
        IpcClient.connect(hello.toString(), { response ->
            val features = Json.parseToJsonElement(response).jsonObject.getValue("features").jsonArray
            handler.features = negotiatedFeatures(offered, features.map { it.jsonPrimitive.content }.toSet())
            handler.features
        }, handler).whenComplete { connection, error ->
            if (error != null) {
                logger.error("连接启动器失败", error)
                notifyPlayer("与启动器的连接失败")
            } else {
                operations = handler.operations
                client = connection
                handler.dmHealthChanged()
                if ("lifecycle.v1" in connection.features()) {
                    connection.emit("lifecycle.state", Codec.JSON, state("loading", false))
                    Minecraft.getInstance().execute(::tick)
                }
            }
        }
        // The socket writer is virtual. Give the last receipt time to flush during JVM shutdown.
        Runtime.getRuntime().addShutdownHook(Thread({
            try {
                finalReceipt?.get(1, TimeUnit.SECONDS)
            } catch (error: Exception) {
                logger.warn("退出回执发送失败", error)
            } finally {
                client?.close()
            }
        }, "rdi-ipc-shutdown"))
    }

    @JvmStatic
    fun ready() {
        loaded = true
        tick()
    }

    @JvmStatic
    fun tick() {
        val connection = client ?: return
        if (!loaded || stopping.get() || "lifecycle.v1" !in connection.features()) return
        if (!readySent) {
            val body = buildJsonObject {
                putJsonArray("operations") { operations.forEach { add(JsonPrimitive(it)) } }
            }
            readySent = connection.emit("lifecycle.ready", Codec.JSON, body.toString().encodeToByteArray())
            if (!readySent) return
        }
        if (DmBridge.FEATURE in connection.features()) publishDmStatus(connection)
        val mc = Minecraft.getInstance()
        val current = when {
            mc.level != null && mc.isLocalServer -> "singleplayer"
            mc.level != null -> "multiplayer"
            mc.screen is TitleScreen -> "title"
            else -> "loading"
        }
        val isHosting = hosting()
        if (lastState == current && lastHosting == isHosting) return
        if (connection.emit("lifecycle.state", Codec.JSON, state(current, isHosting))) {
            lastState = current
            lastHosting = isHosting
        }
    }

    private fun publishDmStatus(connection: IpcClient) {
        val now = System.nanoTime()
        val previous = lastDmPollNanos
        if (previous != null && now - previous < TimeUnit.SECONDS.toNanos(2)) return
        lastDmPollNanos = now
        try {
            val status = dmQuery?.invoke("{}") ?: return
            if (status != lastDmStatus && connection.emit("dm.status", Codec.JSON, status.encodeToByteArray())) {
                lastDmStatus = status
            }
        } catch (error: Exception) {
            logger.warn("房间状态查询失败", error)
        }
    }

    private fun state(name: String, hosting: Boolean) =
        """{"state":"$name","hosting":$hosting}""".encodeToByteArray()

    @JvmStatic
    fun progress(phase: String, sync: String = "unknown", remainingMs: Long = 0): CompletableFuture<Void> {
        val connection = client ?: return CompletableFuture.failedFuture(IOException("启动器连接不可用"))
        val body = buildJsonObject {
            put("phase", phase)
            put("sync", sync)
            put("remainingMs", remainingMs)
        }.toString().encodeToByteArray()
        val receipt = connection.emitAndFlush("lifecycle.shutdown_progress", Codec.JSON, body)
        if (phase == "finished") finalReceipt = receipt
        return receipt
    }

    @JvmStatic
    fun crash(summary: String, path: String?) {
        val connection = client ?: return
        val body = buildJsonObject {
            put("summary", summary)
            put("path", path)
        }.toString().encodeToByteArray()
        finalReceipt = connection.emitAndFlush("lifecycle.crash", Codec.JSON, body)
    }

    internal fun negotiatedFeatures(offered: Set<String>, accepted: Set<String>): Set<String> {
        val features = offered.intersect(accepted)
        return if (DmBridge.FEATURE in features) features else features - TICKET_FEATURE
    }

    fun callDm(method: String, json: String): CompletableFuture<String> {
        val connection = client
        val feature = when (method) {
            "dm.inspect" -> "dm.v1"
            "dm.ticket" -> TICKET_FEATURE
            else -> DmBridge.FEATURE
        }
        if (connection == null || connection.health() == IpcClient.Health.DISCONNECTED) {
            return CompletableFuture.failedFuture(IOException("启动器通信已断开"))
        }
        if (feature !in connection.features()) {
            val message = if (method == "dm.ticket") "启动器不支持DM取票，请更新启动器和游戏核心" else "DM通信不可用"
            return CompletableFuture.failedFuture(IllegalArgumentException(message))
        }
        val timeout = if (method == "dm.ticket") Duration.ofSeconds(45) else Duration.ofSeconds(10)
        return connection.call(method, Codec.JSON, json.encodeToByteArray(), timeout).thenApply { reply ->
            when (reply) {
                is Reply.Error -> throw IOException("${reply.code}: ${reply.message}")
                is Reply.Success -> {
                    if (reply.codec != Codec.JSON) throw IOException("DM响应编码错误")
                    reply.body.decodeToString()
                }
            }
        }
    }

    private fun notifyPlayer(message: String) {
        val mc = Minecraft.getInstance()
        mc.execute { mc.gui.setOverlayMessage(Component.literal(message), false) }
    }

    private fun stopGame() {
        if (!stopping.compareAndSet(false, true)) return
        val mc = Minecraft.getInstance()
        mc.execute { if (mc.isRunning) mc.stop() }
    }

    private class GameHandler(
        game: McpGameInterface,
        private val query: ((String) -> String)?,
        private val dmHealth: ((IpcClient.Health) -> Unit)?,
    ) : IpcClient.Handler {
        @Volatile var features: Set<String> = emptySet()
        private val gameApi = GameOperations(game)
        val operations get() = gameApi.available(features)
        private val unresponsive = AtomicBoolean()

        @Synchronized
        fun dmHealthChanged() {
            val connection = client ?: return
            if (DmBridge.FEATURE in connection.features()) dmHealth?.invoke(connection.health())
        }

        override fun onHealth(health: IpcClient.Health) {
            dmHealthChanged()
            when (health) {
                IpcClient.Health.CONNECTED -> if (unresponsive.getAndSet(false)) notifyPlayer("已恢复与启动器的通信")
                IpcClient.Health.UNRESPONSIVE -> {
                    unresponsive.set(true)
                    notifyPlayer("启动器暂时无响应")
                }
                IpcClient.Health.DISCONNECTED -> if (client != null) notifyPlayer("与启动器的连接已断开")
            }
        }

        override fun onLauncherExit() {
            // Only confirmed launcher death reaches here. A stalled game must also exit on macOS.
            Thread.ofPlatform().daemon().name("rdi-launcher-exit").start {
                Thread.sleep(5000)
                Runtime.getRuntime().halt(1)
            }
            stopGame()
        }

        override fun onRequest(request: Packet.RpcReq): CompletableFuture<Reply> {
            val method = request.method
            val feature = "${method.substringBefore('.')}.v1"
            val gameMethod = method in operations
            if (!gameMethod && feature !in features) {
                return completed(Reply.Error("METHOD_NOT_FOUND", method))
            }
            if (method != "lifecycle.shutdown" && (!loaded || stopping.get())) {
                return completed(Reply.Error("BUSY", "游戏尚未就绪或正在退出"))
            }
            val expected = if (method == "window.set_icon") Codec.JSON_BIN else Codec.JSON
            if (request.meta.codec != expected) return completed(Reply.Error("UNSUPPORTED_CODEC", method))
            val body = request.body
            if (gameMethod) return gameApi.request(method, body)
            return when (method) {
                "lifecycle.shutdown" -> {
                    stopGame()
                    completed(accepted())
                }
                "window.set_title" -> {
                    val title = (Json.parseToJsonElement(body.decodeToString()).jsonObject["title"] as? JsonPrimitive)
                    if (title == null || !title.isString || title.content.length !in 1..64 || '\u0000' in title.content) {
                        return completed(Reply.Error("INVALID_PARAMS", "标题必须为1至64个字符"))
                    }
                    onMainThread { mc ->
                        RdiWindow.setTitle(mc.window, title.content)
                        accepted()
                    }
                }
                "window.set_icon" -> {
                    val data = IpcMeta.splitJsonBin(body)
                    Json.parseToJsonElement(data.json).jsonObject
                    val icon = readWindowIcon(ByteArray(data.binary.remaining()).also { data.binary.get(it) })
                    onMainThread { mc ->
                        RdiWindow.setIcon(mc.window, icon)
                        accepted()
                    }
                }
                "dm.query" -> onMainThread { json(checkNotNull(query)(body.decodeToString())) }
                else -> completed(Reply.Error("METHOD_NOT_FOUND", method))
            }
        }

        private fun onMainThread(action: (Minecraft) -> Reply): CompletableFuture<Reply> {
            val result = CompletableFuture<Reply>()
            val mc = Minecraft.getInstance()
            mc.execute {
                if (!result.isDone) {
                    try {
                        result.complete(action(mc))
                    } catch (error: Exception) {
                        result.completeExceptionally(error)
                    }
                }
            }
            return result
        }

        private fun completed(reply: Reply): CompletableFuture<Reply> = CompletableFuture.completedFuture(reply)
        private fun accepted() = json("""{"accepted":true}""")
        private fun json(body: String) = Reply.Success(Codec.JSON, body.encodeToByteArray())
    }
}
