package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.GuiGraphics
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.components.EditBox
import net.minecraft.client.gui.components.MultiLineLabel
import net.minecraft.client.gui.screens.ConnectScreen
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.multiplayer.ServerData
import net.minecraft.client.multiplayer.resolver.ServerAddress
import net.minecraft.network.chat.Component
import org.slf4j.LoggerFactory
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong

internal class DmJoinScreen(
    private val parent: Screen,
    val launch: DmLaunch? = null,
    val initialHostId: UUID? = launch?.id,
) : Screen(Component.literal(launch?.label ?: "加入房间")) {
    private var autoJoin = initialHostId != null
    private val generation = AtomicLong()
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    private var hostIdBox: EditBox? = null
    private var message = Component.empty()
    private val joinLabel = if (launch != null) "重新进入" else "加入/重连"
    private var joinButton: Button? = null
    private var takeoverButton: Button? = null
    private var joining = false
    /** The room last found without a host; the takeover button acts on it until the ID or the query changes. */
    private var offlineRoom: OfflineRoom? = null
    /** The room fingerprint whose version differences the player chose to join anyway. */
    @Volatile private var acceptedMods: String? = null

    override fun init() {
        if (initialHostId == null) {
            val box = EditBox(font, width / 2 - 120, height / 2 - 30, 240, 20, Component.literal("房间ID"))
            box.setMaxLength(36)
            hostIdBox?.let { box.value = it.value }
            box.setResponder {
                forgetOfflineRoom()
                acceptedMods = null
            }
            box.setEditable(!joining)
            hostIdBox = addRenderableWidget(box)
        }
        joinButton = addRenderableWidget(Button.builder(Component.literal(joinLabel)) { join() }
            .bounds(width / 2 - 120, height / 2 + 5, 240, 20).build())
        setJoining(joining)
        if (!DmPrefetchMode.requested) {
            takeoverButton = addRenderableWidget(Button.builder(Component.literal("接管房间")) { takeOver() }
                .bounds(width / 2 - 120, height / 2 + 32, 240, 20).build())
                .also { it.visible = offlineRoom != null }
        }
        addRenderableWidget(Button.builder(Component.literal("返回")) { onClose() }
            .bounds(width / 2 - 120, height / 2 + 59, 240, 20).build())
        if (autoJoin) {
            autoJoin = false
            join()
        }
    }

    private fun join() {
        if (joining) return
        val id = initialHostId ?: runCatching { UUID.fromString(requireNotNull(hostIdBox).value.trim()) }.getOrElse {
            message = Component.literal("房间ID格式无效")
            return
        }
        val config = DmConfig.fromSystemProperty().getOrElse {
            message = Component.literal("房间服务配置无效")
            return
        } ?: run {
            message = Component.literal("未配置房间服务")
            return
        }
        if (DmPrefetchMode.requested) {
            try {
                DmPrefetchMode.validate(config, id)
            } catch (error: IllegalArgumentException) {
                message = Component.literal(DmPrefetchMode.GUEST_ONLY)
                return
            }
        }
        val token = generation.incrementAndGet()
        forgetOfflineRoom()
        setJoining(true)
        message = Component.literal("正在查询房间…")
        executor.submit {
            runCatching {
                val client = DmHttpClient(config)
                val host = if (launch != null) {
                    DmAutoOpenService.waitForHost(
                        { client.getHost(id).onSuccess(launch::remember) },
                        { update(token, it) },
                    )
                } else {
                    client.getHost(id).getOrThrow()
                }
                require(host.id == id) { "房间编号不符" }
                val gamePort = host.joinPort()
                if (gamePort == null) {
                    if (DmPrefetchMode.requested) {
                        update(token, "房间未开放，预下载试验仅支持访客加入")
                    } else if (host.canOfferTakeover()) {
                        if (launch != null) {
                            Minecraft.getInstance().execute {
                                if (generation.get() == token) DmTakeoverService.beginManual(id, config, parent)
                            }
                            return@runCatching null
                        }
                        val detail = checkMods(client, id, host).detail
                        update(token, if (detail == null) {
                            "房主当前离线，可以接管房间，由你来当房主"
                        } else {
                            "房主当前离线，可以接管房间。你的Mod和房间不一致，接管时要确认按你的Mod更新房间。$detail"
                        })
                        offerTakeover(token, OfflineRoom(id, config))
                    } else {
                        update(token, host.waitMessage())
                    }
                    return@runCatching null
                }
                joinBlocker(checkMods(client, id, host), host)?.let { text ->
                    update(token, text)
                    return@runCatching null
                }
                update(token, "正在连接房间…")
                val joinTicket = DmTickets.joinTicket(id).getOrThrow()
                val latestInfo = client.info().getOrThrow()
                val publicHost = latestInfo.publicHost ?: config.baseUri.host
                val direct = DmEndpoint.parse("${formatHost(publicHost)}:${latestInfo.tunnelPort}").getOrThrow()
                if (DmPrefetchMode.requested) {
                    require(direct.host == "127.0.0.1" || direct.host == "::1") { DmPrefetchMode.GUEST_ONLY }
                }
                val endpoint = config.gateway?.reachableOr(direct) ?: direct
                JoinTarget(
                    id, config, endpoint.host, endpoint.port, gamePort, host.name,
                    endpoint.gameAddress(gamePort), joinTicket, null,
                )
            }.onSuccess { target ->
                Minecraft.getInstance().execute {
                    if (generation.get() != token) return@execute
                    if (target == null) {
                        setJoining(false)
                        return@execute
                    }
                    DmParticipantSession.expect(target.hostId, target.config, target.address, target.joinTicket, target.downloadBps)
                    ConnectScreen.startConnecting(
                        parent,
                        Minecraft.getInstance(),
                        ServerAddress(target.host, target.port),
                        DmServerData(target.name, target.address, target.routePort),
                        false,
                        null,
                    )
                }
            }.onFailure { error ->
                if (generation.get() != token) return@onFailure
                logger.warn("Unable to open DM host {}", id, error)
                update(token, "加入失败：${error.message ?: "未知错误"}")
                Minecraft.getInstance().execute {
                    if (generation.get() == token) setJoining(false)
                }
            }
        }
    }

    private fun setJoining(value: Boolean) {
        joining = value
        hostIdBox?.setEditable(!value)
        joinButton?.active = !value
        joinButton?.visible = launch == null || !value
    }

    /** Compares the static registries with the room's; [ModCheck.detail] names the differing mods. */
    private fun checkMods(client: DmHttpClient, id: UUID, host: DmHostInfo): ModCheck {
        val local = DmModFingerprints.local(null)
        if (host.modFingerprint == null || host.modFingerprint == local.registries.overall) return ModCheck(null, null)
        val room = client.getHostMods(id).getOrThrow() ?: return ModCheck(null, null)
        val difference = DmModFingerprint.diff(room.fingerprint, local)
        if (difference.isEmpty) return ModCheck(null, null)
        return ModCheck(difference, DmModFingerprint.describe(difference, room.fingerprint, local))
    }

    /**
     * A player missing mods cannot get in (NeoForge would refuse the connection anyway), other
     * version differences need a second click, and extra mods only rule out taking over.
     */
    private fun joinBlocker(mods: ModCheck, host: DmHostInfo): String? {
        val difference = mods.difference ?: return null
        return when {
            difference.missing.isNotEmpty() -> "你的整合包缺少房间需要的Mod，无法加入。${mods.detail}"
            difference.changed.isNotEmpty() && acceptedMods != host.modFingerprint -> {
                acceptedMods = host.modFingerprint
                "这些Mod和房间里的版本不同，可能无法进入，再点一次「${joinLabel}」继续。${mods.detail}"
            }
            else -> null
        }
    }

    private fun offerTakeover(token: Long, room: OfflineRoom) {
        Minecraft.getInstance().execute {
            if (generation.get() != token) return@execute
            offlineRoom = room
            takeoverButton?.visible = true
        }
    }

    private fun forgetOfflineRoom() {
        offlineRoom = null
        takeoverButton?.visible = false
    }

    private fun takeOver() {
        val room = offlineRoom ?: return
        generation.incrementAndGet()
        DmTakeoverService.beginManual(room.hostId, room.config, parent)
    }

    private fun update(token: Long, text: String) {
        Minecraft.getInstance().execute {
            if (generation.get() == token) message = Component.literal(text)
        }
    }

    override fun onClose() {
        generation.incrementAndGet()
        Minecraft.getInstance().setScreen(parent)
    }

    override fun removed() {
        generation.incrementAndGet()
        executor.shutdownNow()
        super.removed()
    }

    override fun render(guiGraphics: GuiGraphics, mouseX: Int, mouseY: Int, partialTick: Float) {
        // Screen.render draws the blurred background first; text drawn before it would be blurred too.
        super.render(guiGraphics, mouseX, mouseY, partialTick)
        val heading = launch?.label?.let(Component::literal) ?: title
        guiGraphics.drawCenteredString(font, heading, width / 2, height / 2 - 86, 0xFFFFFF)
        MultiLineLabel.create(font, Component.literal(DmSyncUi.keepNotice), width - 24)
            .renderCentered(guiGraphics, width / 2, height / 2 - 65, font.lineHeight, 0xFFCC66)
        val messageY = if (hostIdBox != null) height / 2 + 90 else height / 2 - 30
        MultiLineLabel.create(font, message, width - 40).renderCentered(guiGraphics, width / 2, messageY)
    }

    private data class OfflineRoom(val hostId: UUID, val config: DmConfig)

    /** Both null when the mods match the room's or the room has not recorded any. */
    private data class ModCheck(val difference: DmModFingerprint.Difference?, val detail: String?)

    private data class JoinTarget(
        val hostId: UUID,
        val config: DmConfig,
        val host: String,
        val port: Int,
        val routePort: Int,
        val name: String,
        val address: String,
        val joinTicket: String,
        val downloadBps: Long?,
    )

    companion object {
        private val logger = LoggerFactory.getLogger(DmJoinScreen::class.java)
        private fun formatHost(value: String): String = when {
            value.startsWith("[") && value.endsWith("]") -> value
            value.contains(':') -> "[$value]"
            else -> value
        }
    }
}

internal fun DmHostInfo.joinPort(): Int? = gamePort?.takeIf { state == "Online" && it in 1..65535 }

internal fun DmHostInfo.canOfferTakeover(): Boolean =
    DmTakeoverService.canStartManually(this) && (takeover == null || takeover == "Electing")

internal fun DmHostInfo.waitMessage(): String = when {
    state == "Leaving" -> "房主正在保存，请稍后重试"
    takeover != null -> "正在接管房间，请稍后重试"
    else -> "暂时无法确认房间状态，请稍后重试"
}

/** Carries the logical port through the login attempt, including asynchronous DNS and TCP setup. */
class DmServerData(name: String, address: String, val routePort: Int) : ServerData(name, address, ServerData.Type.OTHER)
