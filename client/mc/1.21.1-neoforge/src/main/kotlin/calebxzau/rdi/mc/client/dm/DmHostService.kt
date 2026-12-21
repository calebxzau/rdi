package calebxzau.rdi.mc.client.dm

import net.minecraft.ChatFormatting
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.toasts.SystemToast
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.chat.ClickEvent
import net.minecraft.network.chat.Component
import net.minecraft.network.chat.HoverEvent
import net.minecraft.network.chat.MutableComponent
import net.minecraft.util.HttpUtil
import net.minecraft.world.level.storage.LevelResource
import org.slf4j.LoggerFactory
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong
import calebxzau.rdi.mc.client.syncchunk.SyncChunkService

object DmHostService {
    private val logger = LoggerFactory.getLogger(DmHostService::class.java)
    private val generationCounter = AtomicLong()
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    @Volatile
    private var active: Hosting? = null

    enum class State { Connecting, Retrying, Connected }

    private class Hosting(
        val generation: Long,
        val owner: IntegratedServer,
        val hostId: UUID,
        val config: DmConfig,
    ) {
        lateinit var cache: DmWorldCache
        var state: State = State.Connecting
        var tunnel: DmHostTunnel? = null
        var keepNoticeShown = false
        var mods: DmModFingerprint? = null
        @Volatile var sessionId: UUID? = null
        /** Set when the player saves and quits; the session stays up for the final checkpoint. */
        @Volatile var leaving = false
    }

    fun start(hostId: UUID): Result<Unit> {
        val minecraft = Minecraft.getInstance()
        if (active != null) return Result.failure(IllegalStateException("DM房主连接已经存在"))
        if (!minecraft.hasSingleplayerServer() || minecraft.player == null) {
            return Result.failure(IllegalStateException("请先进入单人世界"))
        }
        val config = DmConfig.fromSystemProperty().getOrElse { return Result.failure(it) } ?:
            return Result.failure(IllegalStateException("DM服务器未配置"))
        val server = minecraft.getSingleplayerServer()
            ?: return Result.failure(IllegalStateException("找不到当前单人世界服务器"))
        val cache = DmWorldCache(minecraft.gameDirectory.toPath(), hostId, config, minecraft.user.profileId)
        if (server.getWorldPath(LevelResource.ROOT).toAbsolutePath().normalize() != cache.world)
            return Result.failure(IllegalStateException("请从房间列表打开房间副本"))
        val opened = runCatching { cache.session.read().confirmed }.getOrElse { return Result.failure(it) }
        try {
            if (!server.isPublished && !server.publishServer(null, false, HttpUtil.getAvailablePort())) {
                return Result.failure(IllegalStateException("无法开放单人世界"))
            }
        } catch (error: Throwable) {
            logger.error("Failed to publish integrated server for DM host {}", hostId, error)
            return Result.failure(IllegalStateException("无法开放单人世界", error))
        }
        val mods = runCatching { DmModFingerprints.local(server) }.getOrElse { error ->
            logger.error("Failed to read the mod fingerprint for DM host {}", hostId, error)
            return Result.failure(IllegalStateException("无法读取当前的Mod列表", error))
        }
        val hosting = Hosting(generationCounter.incrementAndGet(), server, hostId, config)
        hosting.cache = cache
        hosting.mods = mods
        active = hosting
        executor.submit {
            val client = DmHttpClient(config)
            val stale = client.getHost(hostId).mapCatching { host ->
                check(host.state == "Offline") { "房间当前不可托管，请稍后重试" }
                host.version() != opened
            }
            if (stale.getOrDefault(false) || stale.isFailure) {
                stale.exceptionOrNull()?.let { error -> logger.error("Failed to check DM world freshness for {}", hostId, error) }
                minecraft.execute {
                    if (!isCurrent(hosting)) return@execute
                    active = null
                    DmTakeoverService.onHostingFailed(hostId)
                    sendMessage(minecraft, if (stale.isFailure) {
                        "无法确认DM房间状态：${stale.exceptionOrNull()?.message ?: "网络错误"}"
                    } else {
                        "房间已由其他玩家接管，这个世界已过期。请通过「加入DM房间」进入"
                    })
                }
                return@submit
            }
            val room = client.getHostMods(hostId).getOrElse { error ->
                logger.error("Failed to read the mods of DM host {}", hostId, error)
                failHosting(minecraft, hosting, "无法确认房间的Mod：${error.message ?: "网络错误"}")
                return@submit
            }
            // Rooms from before fingerprints, or created by an older client, record one on the next checkpoint.
            val difference = room?.let { DmModFingerprint.diff(it.fingerprint, mods) }
            if (room != null && difference != null && !difference.isEmpty) {
                val detail = DmModFingerprint.describe(difference, room.fingerprint, mods)
                logger.warn("Mods differ from DM host {}: {}", hostId, detail)
                minecraft.execute {
                    if (!isCurrent(hosting)) return@execute
                    // Nobody asked an automatic takeover winner to change the room; let someone else host.
                    if (DmTakeoverService.isAutomatic(hostId)) {
                        failHosting(minecraft, hosting, "你的Mod和房间不一致，已停止托管，房间里的世界没有改动。$detail")
                        return@execute
                    }
                    minecraft.setScreen(DmModUpdateScreen(
                        detail,
                        onConfirm = {
                            logger.info("Updating the mods of DM host {} to this player's", hostId)
                            executor.submit { connect(minecraft, hosting, client) }
                        },
                        onCancel = { failHosting(minecraft, hosting, "已取消托管，房间里的世界没有改动") },
                    ))
                }
                return@submit
            }
            connect(minecraft, hosting, client)
        }
        sendMessage(minecraft, Component.literal("正在连接DM房间 ").append(copyableHostId(hostId)))
        return Result.success(Unit)
    }

    /** Runs on [executor]: looks up the gateway, then opens the tunnel on the client thread. */
    private fun connect(minecraft: Minecraft, hosting: Hosting, client: DmHttpClient) {
        val config = hosting.config
        client.info().onSuccess { info ->
            val publicHost = info.publicHost ?: config.baseUri.host
            val endpoint = DmEndpoint.parse("${formatHost(publicHost)}:${info.tunnelPort}")
                .getOrElse { error -> throw IllegalArgumentException("DM网关地址无效：${error.message}", error) }
            info.serverTimeSeconds?.let(DmJoinGate::syncClock)
            minecraft.execute {
                if (!isCurrent(hosting)) return@execute
                startTunnel(minecraft, hosting, endpoint)
            }
        }.onFailure { error ->
            logger.error("Failed to query DM gateway information", error)
            failHosting(minecraft, hosting, "无法取得DM网关信息：${error.message ?: "网络错误"}")
        }
    }

    private fun failHosting(minecraft: Minecraft, hosting: Hosting, message: String) {
        minecraft.execute {
            if (!isCurrent(hosting)) return@execute
            active = null
            DmTakeoverService.onHostingFailed(hosting.hostId)
            sendMessage(minecraft, message)
        }
    }

    /** The room [server] is hosting, if any. Called from login threads. */
    fun hostedRoom(server: IntegratedServer): UUID? = active?.takeIf { it.owner === server }?.hostId

    internal data class JoinSession(val hostId: UUID, val config: DmConfig, val sessionId: UUID)

    internal fun joinSession(server: IntegratedServer): JoinSession? {
        val hosting = active?.takeIf { it.owner === server && !it.leaving } ?: return null
        val sessionId = hosting.sessionId ?: return null
        return JoinSession(hosting.hostId, hosting.config, sessionId)
    }

    fun autoStartIfAssociated() {
        val minecraft = Minecraft.getInstance()
        val server = minecraft.getSingleplayerServer() ?: return
        val root = server.getWorldPath(LevelResource.ROOT)
        val path = root.toAbsolutePath().normalize()
        val hosting = minecraft.gameDirectory.toPath().toAbsolutePath().normalize().resolve("rdi/dm/hosting")
        if (path.fileName.toString() != "world" || path.parent?.parent != hosting) return
        val id = UUID.fromString(path.parent.fileName.toString())
        start(id).onFailure { error ->
            logger.warn("DM自动托管失败", error)
            DmTakeoverService.onHostingFailed(id)
            sendMessage(minecraft, "无法开始托管，${error.message}")
        }
    }

    private fun startTunnel(minecraft: Minecraft, hosting: Hosting, endpoint: DmEndpoint) {
        val targetPort = hosting.owner.port
        if (targetPort !in 1..65535) {
            active = null
            DmTakeoverService.onHostingFailed(hosting.hostId)
            sendMessage(minecraft, "单人世界端口无效")
            return
        }
        DmStrictCaptureGuard.begin(hosting.owner)
        val claimId = DmTakeoverService.claimFor(hosting.hostId)
        val tunnel = DmHostTunnel({
            hosting.cache.session.registrationBase {
                DmHttpClient(hosting.config).getHost(hosting.hostId).getOrThrow().version()
            }
        }, endpoint, hosting.hostId, targetPort, claimId = claimId, listener = object : DmHostTunnel.Listener {
            override fun onReady(session: UUID, gamePort: Int) {
                minecraft.execute {
                    if (!isCurrent(hosting)) return@execute
                    if (gamePort !in 1..65535) {
                        logger.error("DM gateway returned invalid game port {} for host {}", gamePort, hosting.hostId)
                        stop()
                        return@execute
                    }
                    hosting.state = State.Connected
                    hosting.sessionId = session
                    SyncChunkService.begin(hosting.hostId, session, hosting.owner)
                    DmWorldCheckpointService.begin(hosting.hostId, session, hosting.owner, hosting.config, hosting.mods, DmModFingerprints.playerId())
                    DmTakeoverService.onHostingReady(hosting.hostId)
                    sendMessage(minecraft, Component.literal("DM房间已上线：").append(copyableHostId(hosting.hostId)))
                    if (!hosting.keepNoticeShown) {
                        hosting.keepNoticeShown = true
                        sendMessage(minecraft, "原单人存档保留在单人列表。换房主或重开后仅保留标记的同步区块与玩家周围3×3，请记得标记第二基地和铁路")
                    }
                }
            }

            override fun onRetry(attempt: Int, reason: String) {
                minecraft.execute {
                    if (!isCurrent(hosting)) return@execute
                    if (hosting.state != State.Retrying) sendMessage(minecraft, "DM网关连接中断，正在重试")
                    hosting.sessionId = null
                    hosting.state = State.Retrying
                    DmWorldCheckpointService.pause(hosting.owner, "DM网关连接中断，世界同步暂时不可用")
                    SyncChunkService.pause(hosting.owner, "DM网关连接中断，世界同步暂时不可用")
                }
            }

            override fun onTerminal(failure: DmHostTunnel.TerminalFailure) {
                minecraft.execute {
                    if (!isCurrent(hosting)) return@execute
                    active = null
                    hosting.tunnel = null
                    if (failure == DmHostTunnel.TerminalFailure.ClaimRefused) {
                        DmTakeoverService.onClaimRefused(hosting.hostId)
                    } else {
                        DmTakeoverService.onHostingFailed(hosting.hostId)
                    }
                    DmWorldCheckpointService.stop(hosting.owner)
                    SyncChunkService.stop(hosting.owner)
                    sendMessage(minecraft, failure.message)
                    SystemToast.add(
                        minecraft.toasts, SystemToast.SystemToastId.WORLD_ACCESS_FAILURE,
                        Component.literal("房间同步已停止"),
                        Component.literal("后续进度不会上传，请尽快保存并退出。"),
                    )
                }
            }
        })
        hosting.tunnel = tunnel
        try {
            tunnel.start()
        } catch (error: Throwable) {
            active = null
            tunnel.close()
            DmTakeoverService.onHostingFailed(hosting.hostId)
            DmWorldCheckpointService.stop(hosting.owner)
            SyncChunkService.stop(hosting.owner)
            logger.error("Failed to start DM tunnel for host {}", hosting.hostId, error)
            sendMessage(minecraft, "无法启动DM网关连接：${error.message ?: "未知错误"}")
        }
    }

    /**
     * Called as the player leaves the hosted world. A connected host keeps its gateway session so the
     * world can finish saving and upload a final checkpoint ([announceLeaving], [finishLeaving]);
     * returns false when there is nothing to keep and the caller should stop as before.
     */
    fun beginLeaving(): Boolean {
        val current = active ?: return false
        if (current.state != State.Retrying && (current.state != State.Connected || current.sessionId == null)) return false
        // Minecraft.disconnect clears singleplayerServer before LoggingOut fires; the server thread is still running.
        if (current.owner.isShutdown) return false
        current.leaving = true
        if (current.state == State.Retrying) current.tunnel?.close()
        logger.info("DM host {} is leaving; keeping the session for the final checkpoint", current.hostId)
        return true
    }

    fun isLeaving(server: IntegratedServer): Boolean = active?.let { it.leaving && it.owner === server } ?: false

    /** Server thread, before guests are disconnected, so they wait instead of seeing the room online. */
    fun announceLeaving(server: IntegratedServer) {
        val current = active?.takeIf { it.leaving && it.owner === server } ?: return
        val session = current.sessionId ?: return
        DmHttpClient(current.config).announceLeaving(current.hostId, session)
            .onFailure { error -> logger.warn("Failed to tell the DM master that host {} is leaving", current.hostId, error) }
    }

    /** Server thread, after the final checkpoint: closes the session so the room goes offline. */
    fun finishLeaving(server: IntegratedServer) {
        val current = active?.takeIf { it.leaving && it.owner === server } ?: return
        current.tunnel?.close()
        Minecraft.getInstance().execute { if (active === current) stop() }
    }

    fun stop(): Boolean {
        val current = active ?: return false
        active = null
        current.tunnel?.close()
        DmWorldCheckpointService.stop(current.owner)
        SyncChunkService.stop(current.owner)
        return true
    }

    fun onTick() {
        val current = active ?: return
        val minecraft = Minecraft.getInstance()
        if (!current.leaving && (!minecraft.hasSingleplayerServer() || minecraft.getSingleplayerServer() !== current.owner)) stop()
    }

    /** `/dm status`; the room ID in it can be clicked to copy. */
    fun status(): Component {
        val current = active ?: return Component.literal("DM房主：未运行")
        val state = when (current.state) {
            State.Connecting -> "连接中"
            State.Retrying -> "重试中"
            State.Connected -> "已连接"
        }
        return Component.literal("DM房主：${state}，房间：")
            .append(copyableHostId(current.hostId))
            .append("；${DmWorldCheckpointService.status()}")
    }

    private fun isCurrent(hosting: Hosting): Boolean = active === hosting && !hosting.leaving &&
        hosting.generation == active?.generation &&
        Minecraft.getInstance().hasSingleplayerServer() &&
        Minecraft.getInstance().getSingleplayerServer() === hosting.owner

    /**
     * The room ID underlined, then a green 「[点此复制]」; a click on either copies the ID that guests
     * type into 「加入DM房间」. The parts hang off an unstyled root, because appended parts take on
     * the style of the part they are appended to.
     */
    private fun copyableHostId(hostId: UUID): Component {
        val id = hostId.toString()
        return Component.empty()
            .append(copyable(id, id, "点此复制房间ID").withStyle(ChatFormatting.UNDERLINE))
            .append(" ")
            .append(copyable("[点此复制]", id, "点此复制房间ID").withStyle(ChatFormatting.GREEN))
    }

    /** [text] that copies [value] when clicked and shows [hint] on hover. */
    private fun copyable(text: String, value: String, hint: String): MutableComponent =
        Component.literal(text).withStyle { style ->
            style.withClickEvent(ClickEvent(ClickEvent.Action.COPY_TO_CLIPBOARD, value))
                .withHoverEvent(HoverEvent(HoverEvent.Action.SHOW_TEXT, Component.literal(hint)))
        }

    private fun formatHost(value: String): String = when {
        value.startsWith("[") && value.endsWith("]") -> value
        value.contains(':') -> "[$value]"
        else -> value
    }

    private fun sendMessage(minecraft: Minecraft, message: String) = sendMessage(minecraft, Component.literal(message))

    private fun sendMessage(minecraft: Minecraft, message: Component) {
        minecraft.player?.displayClientMessage(message, false) ?: minecraft.gui.chat.addMessage(message)
    }
}
