package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.client.dm.v3.Version
import com.google.gson.JsonParser
import io.netty.util.NetUtil
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import net.minecraft.ChatFormatting
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.DisconnectedScreen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.chat.Component
import net.minecraft.network.chat.MutableComponent
import net.minecraft.world.level.storage.LevelResource
import org.slf4j.LoggerFactory
import java.net.ServerSocket
import java.util.Collections
import java.util.UUID
import java.util.WeakHashMap
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.atomic.AtomicLong
import calebxzau.rdi.mc.client.syncchunk.SyncChunkService

object DmHostService {
    private val logger = LoggerFactory.getLogger(DmHostService::class.java)
    private val generationCounter = AtomicLong()
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    @Volatile
    private var active: Hosting? = null
    // A published socket can still accept logins while the integrated server is saving and stopping.
    private val retiredRooms = Collections.synchronizedMap(WeakHashMap<IntegratedServer, UUID>())

    enum class State { Connecting, Retrying, Connected }

    private class Hosting(
        val generation: Long,
        val owner: IntegratedServer,
        val hostId: UUID,
        val config: DmConfig,
        val cache: DmWorldCache,
        val mods: DmModFingerprint,
        val ipc: DmBridge.Session,
    ) {
        val claimId = DmTakeoverService.claimFor(hostId)
        var preparation: Future<*>? = null
        var state: State = State.Connecting
        @Volatile var tunnel: DmHostTunnel? = null
        @Volatile var launcherTunnel: DmLauncherTunnel? = null

        fun isReady(id: UUID): Boolean = if (DmIpc.launcherTunnel) {
            launcherTunnel?.isReady(id) == true
        } else tunnel?.isReady(id) == true

        fun closeTunnel() {
            launcherTunnel?.close()
            tunnel?.close()
        }

        val startedAt = System.nanoTime()
        var openingShown = false
        var opened = false
        @Volatile var sessionId: UUID? = null
        /** Set when the player saves and quits; the session stays up for the final checkpoint. */
        @Volatile var leaving = false
    }

    internal fun ipcSession(): DmIpc.Session? = active?.let {
        DmIpc.Session(it.hostId, it.sessionId, it.generation, it.leaving, it.state)
    }

    internal fun hosting(): Boolean = active != null

    internal fun ownsIpcSession(ipc: DmBridge.Session): Boolean = active?.ipc === ipc

    fun start(hostId: UUID): Result<Unit> {
        if (DmPrefetchMode.requested) return Result.failure(IllegalStateException(DmPrefetchMode.GUEST_ONLY))
        val minecraft = Minecraft.getInstance()
        if (active != null) return Result.failure(IllegalStateException("已经在开放房间"))
        if (!minecraft.hasSingleplayerServer() || minecraft.player == null) {
            return Result.failure(IllegalStateException("请先进入单人世界"))
        }
        val config = DmConfig.fromSystemProperty().getOrElse { return Result.failure(it) } ?:
            return Result.failure(IllegalStateException("未配置房间服务"))
        val server = minecraft.getSingleplayerServer()
            ?: return Result.failure(IllegalStateException("找不到当前单人世界服务器"))
        if (retiredRooms.containsKey(server)) return Result.failure(IllegalStateException("请重新打开房间"))
        if (server.isPublished) {
            return Result.failure(IllegalStateException("请先关闭局域网世界，再重新打开房间"))
        }
        val cache = DmWorldCache(minecraft.gameDirectory.toPath(), hostId, config, minecraft.dmAccountId())
        if (server.getWorldPath(LevelResource.ROOT).toAbsolutePath().normalize() != cache.world)
            return Result.failure(IllegalStateException("请从房间列表打开房间副本"))
        val opened = if (DmIpc.launcherWriter) null else {
            runCatching { cache.session.read().confirmed }.getOrElse { return Result.failure(it) }
        }
        val mods = runCatching { DmModFingerprints.local(server) }.getOrElse { error ->
            logger.error("Failed to read the mod fingerprint for DM host {}", hostId, error)
            return Result.failure(IllegalStateException("无法读取当前的Mod列表", error))
        }
        val ipc = runCatching { DmIpc.startHosting(cache, DmTakeoverService.ipcSession(hostId), opened) }
            .getOrElse { return Result.failure(it) }
        val expected = checkNotNull(DmIpc.confirmed(ipc))
        val hosting = Hosting(generationCounter.incrementAndGet(), server, hostId, config, cache, mods, ipc)
        active = hosting
        return runCatching {
            prepare(minecraft, hosting) {
                val cancelled = { active !== hosting || hosting.leaving || Thread.currentThread().isInterrupted }
                val client = DmHttpClient(config, cancelled = cancelled)
                val room = if (hosting.claimId == null) client.getHost(hostId).getOrThrow() else {
                    DmTakeoverService.readClaimedHost(cancelled, { Thread.sleep(250) }) {
                        client.getHost(hostId).getOrThrow()
                    }
                }
                check(room.id == hostId && room.state == "Offline") { "房间当前不可托管，请稍后重试" }
                check(room.version() == expected) { "房间已由其他玩家接管，这个世界已过期。请通过「加入房间」进入" }
                val recorded = client.getHostMods(hostId).getOrThrow()
                check(room.modpackSource != "v2" || recorded != null) { "房间缺少Mod指纹，无法接管" }
                val difference = recorded?.let { DmModFingerprint.diff(it.fingerprint, mods) }
                if (recorded != null && difference != null && !difference.isEmpty) {
                    val detail = DmModFingerprint.describe(difference, recorded.fingerprint, mods)
                    logger.warn("Mods differ from DM host {}: {}", hostId, detail)
                    check(room.modpackSource != "v2") { "房间已锁定整合包修订，请先修复再接管。$detail" }
                    onClient(minecraft, hosting) {
                        check(!DmTakeoverService.isAutomatic(hostId)) { "你的Mod和房间不一致，已停止托管。$detail" }
                        minecraft.setScreen(DmModUpdateScreen(
                            detail,
                            onConfirm = {
                                onClient(minecraft, hosting) {
                                    prepare(minecraft, hosting) { connect(minecraft, hosting, client) }
                                }
                            },
                            onCancel = {
                                onClient(minecraft, hosting) { failHosting(minecraft, hosting, "已取消托管") }
                            },
                        ))
                    }
                } else {
                    connect(minecraft, hosting, client)
                }
            }
        }.onFailure { error ->
            logger.error("Failed to prepare DM host {}", hostId, error)
            if (active === hosting) stop()
        }
    }

    private fun prepare(minecraft: Minecraft, hosting: Hosting, action: () -> Unit) {
        hosting.preparation = executor.submit {
            try {
                action()
            } catch (error: Throwable) {
                if (active !== hosting || hosting.leaving) return@submit
                logger.error("DM host preparation failed for {}", hosting.hostId, error)
                onClient(minecraft, hosting) { failHosting(minecraft, hosting, error.message ?: "无法开始托管") }
            }
        }
    }

    private fun onClient(minecraft: Minecraft, hosting: Hosting, action: () -> Unit) {
        minecraft.execute {
            if (!isCurrent(hosting)) return@execute
            try {
                action()
            } catch (error: Throwable) {
                logger.error("DM host callback failed for {}", hosting.hostId, error)
                if (isCurrent(hosting)) failHosting(minecraft, hosting, error.message ?: "托管失败")
            }
        }
    }

    /** Only the client thread can publish, after the room, mods and gateway have been checked. */
    private fun connect(minecraft: Minecraft, hosting: Hosting, client: DmHttpClient) {
        val info = client.info().getOrThrow()
        check(info.worldCheckpointApiVersion == 3) { "房间存档同步版本不匹配" }
        val endpoint = DmIpc.network.endpoint(info, hosting.config)
        onClient(minecraft, hosting) {
            check(DmTakeoverService.claimFor(hosting.hostId) == hosting.claimId) { "接管资格已失效" }
            info.serverTimeSeconds?.let(DmJoinGate::syncClock)
            val server = hosting.owner
            // A LAN publication can race with the room and fingerprint checks above.
            check(!server.isPublished) { "请先关闭局域网世界，再重新打开房间" }
            // Vanilla probes a wildcard socket. Use the same IPv4 loopback as the DM tunnel.
            val port = ServerSocket(0, 1, NetUtil.LOCALHOST4).use { it.localPort }
            check(server.publishServer(null, false, port)) { "无法开放单人世界" }
            startTunnel(minecraft, hosting, endpoint)
        }
    }

    private fun failHosting(minecraft: Minecraft, hosting: Hosting, message: String, claimRefused: Boolean = false) {
        if (!isCurrent(hosting)) return
        val published = hosting.owner.isPublished
        stop()
        // The takeover flow owns its own exit screen and claim release.
        if (hosting.claimId != null && DmTakeoverService.claimFor(hosting.hostId) == hosting.claimId) {
            if (claimRefused) DmTakeoverService.onClaimRefused(hosting.hostId)
            else DmTakeoverService.onHostingFailed(hosting.hostId)
            return
        }
        if (!published) {
            sendMessage(minecraft, message)
            return
        }
        // IntegratedServer has no unpublish operation. Close the world through the normal save path.
        runCatching { minecraft.level?.disconnect() }
            .onFailure { logger.error("Failed to disconnect the DM level", it) }
        runCatching {
            DmGame.clearLevel(minecraft)
            minecraft.setScreen(DisconnectedScreen(TitleScreen(), Component.literal("房间已关闭"), Component.literal(message)))
        }.onFailure { error ->
            logger.error("Failed to close the published DM world", error)
            if (minecraft.getSingleplayerServer() === hosting.owner) hosting.owner.halt(false)
        }
    }

    /** The room [server] is hosting, if any. Called from login threads. */
    fun hostedRoom(server: IntegratedServer): UUID? =
        active?.takeIf { it.owner === server }?.hostId ?: retiredRooms[server]

    internal data class JoinSession(val hostId: UUID, val config: DmConfig, val sessionId: UUID)

    internal fun joinSession(server: IntegratedServer): JoinSession? {
        val hosting = active?.takeIf { it.owner === server && !it.leaving } ?: return null
        val sessionId = hosting.sessionId ?: return null
        if (!hosting.isReady(sessionId)) return null
        return JoinSession(hosting.hostId, hosting.config, sessionId)
    }

    fun autoStartIfAssociated() {
        if (DmPrefetchMode.requested) return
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
            DmIpc.failOpening(id, error.message ?: "无法开始托管")
            sendMessage(minecraft, "无法开始托管，${error.message}")
        }
    }

    private fun bind(
        minecraft: Minecraft, hosting: Hosting, session: UUID, gamePort: Int, confirmed: Version?,
    ) {
        onClient(minecraft, hosting) {
            if (!hosting.isReady(session)) return@onClient
            check(gamePort in 1..65535) { "房间端口无效" }
            if (!hosting.opened) {
                check(DmTakeoverService.claimFor(hosting.hostId) == hosting.claimId) { "接管资格已失效" }
            }
            confirmed?.let { DmIpc.confirmed(hosting.ipc, it) }
            SyncChunkService.begin(hosting.hostId, session, hosting.owner, hosting.ipc)
            DmWorldCheckpointService.begin(
                hosting.hostId, session, hosting.owner, hosting.config, hosting.mods,
                DmModFingerprints.playerId(), hosting.ipc,
            )
            // Install the login binding before opening the launcher gate. Only
            // report this session as connected after admission is acknowledged.
            hosting.sessionId = session
            val tunnel = hosting.launcherTunnel
            if (tunnel == null) {
                connected(minecraft, hosting)
            } else {
                executor.execute {
                    try {
                        if (tunnel.accept(session)) onClient(minecraft, hosting) {
                            if (hosting.sessionId == session && tunnel.isReady(session)) connected(minecraft, hosting)
                        }
                    } catch (error: Exception) {
                        logger.error("DM gateway admission failed for {}", hosting.hostId, error)
                        onClient(minecraft, hosting) {
                            if (tunnel.isReady(session)) failHosting(minecraft, hosting, "无法开放房间")
                        }
                    }
                }
            }
        }
    }

    private fun connected(minecraft: Minecraft, hosting: Hosting) {
        hosting.state = State.Connected
        if (hosting.opened) {
            sendMessage(minecraft, "房间已重新连接")
        } else {
            sendMessage(minecraft, Component.literal("房间已开放，好友可以从RDI加入了！").withStyle(ChatFormatting.GREEN))
            hosting.opened = true
            DmTakeoverService.onHostingReady(hosting.hostId)
        }
    }

    private fun pause(minecraft: Minecraft, hosting: Hosting, reason: String) {
        onClient(minecraft, hosting) {
            if (hosting.state == State.Retrying && hosting.sessionId == null) return@onClient
            sendMessage(minecraft, "房间连接中断，正在重新连接…")
            hosting.sessionId = null
            hosting.state = State.Retrying
            DmIpc.failure(hosting.ipc, reason)
            DmWorldCheckpointService.pause(hosting.owner, SyncChunkService.CONNECTION_PAUSED)
            SyncChunkService.pause(hosting.owner, SyncChunkService.CONNECTION_PAUSED)
        }
    }

    private fun startTunnel(minecraft: Minecraft, hosting: Hosting, endpoint: DmEndpoint) {
        val targetPort = hosting.owner.port
        check(targetPort in 1..65535) { "单人世界端口无效" }
        DmStrictCaptureGuard.begin(hosting.owner)
        if (DmIpc.launcherTunnel) {
            val tunnel = DmLauncherTunnel(
                hosting.ipc, hosting.hostId, hosting.claimId, targetPort,
                ready = { session, gamePort, version -> bind(minecraft, hosting, session, gamePort, version) },
                retry = { reason -> pause(minecraft, hosting, reason) },
                failed = { reason, refused ->
                    onClient(minecraft, hosting) { failHosting(minecraft, hosting, reason, refused) }
                },
            )
            hosting.launcherTunnel = tunnel
            tunnel.start()
            return
        }
        var attemptId: UUID? = null
        var claim = hosting.claimId
        val tunnel = DmHostTunnel({
            val cancelled = { active !== hosting || hosting.leaving || Thread.currentThread().isInterrupted }
            if (DmIpc.launcherWriter) {
                check(!cancelled()) { "房间已关闭" }
                val id = newCycle()
                attemptId = id
                val result = DmIpc.operation(hosting.ipc, "dm.registration", hosting.hostId, buildJsonObject {
                    put("attemptId", id.toString())
                    claim?.let { put("claimId", it.toString()) }
                })
                JsonParser.parseString(result.toString()).asJsonObject.getAsJsonObject("confirmed").asVersion()
            } else {
                hosting.cache.session.registrationBase(cancelled) {
                    DmHttpClient(hosting.config, cancelled = cancelled).getHost(hosting.hostId).getOrThrow().version()
                }
            }
        }, hosting.config.gateway ?: endpoint, hosting.hostId, targetPort, direct = endpoint,
            claimId = hosting.claimId, tickets = DmTickets, listener = object : DmHostTunnel.Listener {
            override fun onReady(session: UUID, gamePort: Int) {
                claim = null
                val confirmed = if (DmIpc.launcherWriter) {
                    val result = DmIpc.operation(hosting.ipc, "dm.ready", hosting.hostId, buildJsonObject {
                        put("attemptId", checkNotNull(attemptId).toString())
                        put("sessionId", session.toString())
                    })
                    JsonParser.parseString(result.toString()).asJsonObject.getAsJsonObject("confirmed").asVersion()
                } else null
                bind(minecraft, hosting, session, gamePort, confirmed)
            }

            override fun onRetry(attempt: Int, reason: String) {
                pause(minecraft, hosting, reason)
                if (DmIpc.launcherWriter && !hosting.leaving && active === hosting) {
                    attemptId?.let { id ->
                        DmIpc.operation(hosting.ipc, "dm.disconnected", hosting.hostId, buildJsonObject {
                            put("attemptId", id.toString())
                        })
                    }
                    attemptId = null
                }
            }

            override fun onTerminal(failure: DmHostTunnel.TerminalFailure) {
                onClient(minecraft, hosting) {
                    failHosting(minecraft, hosting, failure.message, failure == DmHostTunnel.TerminalFailure.ClaimRefused)
                }
            }
        })
        hosting.tunnel = tunnel
        tunnel.start()
    }

    /**
     * Called as the player leaves the hosted world. A connected host keeps its gateway session so the
     * world can finish saving and upload a final checkpoint ([announceLeaving], [finishLeaving]);
     * returns false when there is nothing to keep and the caller should stop as before.
     */
    fun beginLeaving(): Boolean {
        val current = active ?: return false
        if (current.leaving) return true
        if (current.state != State.Retrying && current.sessionId == null) return false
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
        val session = current.sessionId
        if (session == null && !DmIpc.launcherTunnel) return
        val result = if (DmIpc.launcherWriter) {
            runCatching {
                DmIpc.operation(current.ipc, "dm.leaving", current.hostId, buildJsonObject {
                    put("sessionId", session?.toString())
                }, timeoutMillis = 3_000L)
            }
        } else {
            DmHttpClient(current.config).announceLeaving(current.hostId, checkNotNull(session))
        }
        result.onFailure { error -> logger.warn("Failed to tell the DM master that host {} is leaving", current.hostId, error) }
    }

    /** Server thread, after the final checkpoint: closes the session so the room goes offline. */
    fun finishLeaving(server: IntegratedServer) {
        val current = active?.takeIf { it.leaving && it.owner === server } ?: return
        closeAfterStop(current)
    }

    /** Unexpected exit before the client received the login/logout transition. */
    internal fun abortStoppedHost(server: IntegratedServer) {
        val current = active?.takeIf { it.owner === server } ?: return
        DmIpc.failure(current.ipc, "房间服务器异常停止，最终存档未同步", terminal = true)
        DmIpc.progress("finished", "failed")
        closeAfterStop(current)
    }

    private fun closeAfterStop(current: Hosting) {
        runCatching { current.closeTunnel() }.onFailure { logger.error("Failed to close DM tunnel", it) }
        DmIpc.leave(current.ipc)
        Minecraft.getInstance().execute { if (active === current) stop() }
    }

    fun stop(): Boolean {
        val current = active ?: return false
        if (current.owner.isPublished) retiredRooms[current.owner] = current.hostId
        active = null
        if (DmTakeoverService.ipcSession(current.hostId) === current.ipc) {
            DmIpc.phase(current.ipc, DmIpc.Phase.Recovering)
        } else {
            DmIpc.leave(current.ipc)
        }
        current.preparation?.cancel(true)
        runCatching { current.closeTunnel() }.onFailure { logger.error("Failed to close DM tunnel", it) }
        runCatching { DmWorldCheckpointService.stop(current.owner) }.onFailure { logger.error("Failed to stop DM checkpoints", it) }
        runCatching { SyncChunkService.stop(current.owner) }.onFailure { logger.error("Failed to stop DM sync chunks", it) }
        return true
    }

    fun onTick() {
        val current = active ?: return
        val minecraft = Minecraft.getInstance()
        if (current.leaving) return
        if (DmIpc.launcherWriter && current.ipc.ended.isDone) {
            failHosting(minecraft, current, "启动器通信已断开，已停止托管")
            return
        }
        if (!minecraft.hasSingleplayerServer() || minecraft.getSingleplayerServer() !== current.owner) {
            stop()
        } else if (current.state == State.Connecting && !current.openingShown &&
            System.nanoTime() - current.startedAt >= 2_000_000_000L) {
            current.openingShown = true
            minecraft.gui.setOverlayMessage(Component.literal("正在开放房间…"), false)
        }
    }

    /** `/rdi host status`; the room ID in it can be clicked to copy. */
    fun status(): Component {
        val current = active ?: return Component.literal("房主连接：未运行")
        val state = when (current.state) {
            State.Connecting -> "连接中"
            State.Retrying -> "重试中"
            State.Connected -> "已连接"
        }
        return Component.literal("房主连接：${state}，房间：")
            .append(copyableHostId(current.hostId))
            .append("；${DmWorldCheckpointService.status(current.hostId, current.sessionId)}")
    }

    private fun isCurrent(hosting: Hosting): Boolean = active === hosting && !hosting.leaving &&
        hosting.generation == active?.generation &&
        Minecraft.getInstance().hasSingleplayerServer() &&
        Minecraft.getInstance().getSingleplayerServer() === hosting.owner

    /**
     * The room ID underlined, then a green 「[点此复制]」; a click on either copies the ID that guests
     * type into 「加入房间」. The parts hang off an unstyled root, because appended parts take on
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
        Component.literal(text).withStyle { style -> DmGame.copyable(style, value, hint) }

    private fun sendMessage(minecraft: Minecraft, message: String) = sendMessage(minecraft, Component.literal(message))

    private fun sendMessage(minecraft: Minecraft, message: Component) {
        minecraft.player?.displayClientMessage(message, false) ?: minecraft.gui.chat.addMessage(message)
    }
}
