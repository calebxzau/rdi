package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.mixin.DmIntegratedPauseAccessor
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.GuiGraphics
import net.minecraft.client.gui.screens.ConnectScreen
import net.minecraft.client.gui.screens.DisconnectedScreen
import net.minecraft.client.gui.screens.GenericDirtMessageScreen
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.gui.screens.worldselection.WorldOpenFlows
import net.minecraft.client.multiplayer.ServerData
import net.minecraft.client.multiplayer.resolver.ServerAddress
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.chat.ClickEvent
import net.minecraft.network.chat.Component
import net.minecraft.network.chat.HoverEvent
import net.minecraft.network.chat.Style
import net.minecraft.world.level.storage.LevelStorageSource
import java.nio.file.Path
import java.util.UUID
import java.util.concurrent.atomic.AtomicReference

internal fun Minecraft.dmAccountId(): UUID = requireNotNull(user.profileId) { "当前玩家未登录" }

/** 1.20.1 draws the background separately from the widgets. */
abstract class DmScreen(title: Component) : Screen(title) {
    override fun render(graphics: GuiGraphics, mouseX: Int, mouseY: Int, partialTick: Float) {
        renderBackground(graphics)
        super.render(graphics, mouseX, mouseY, partialTick)
    }
}

internal object DmGame {
    const val layout = "1.20.1"
    const val requiresLauncher = true
    private var opening: (() -> Unit)? = null

    fun serverPaused(server: IntegratedServer): Boolean = (server as DmIntegratedPauseAccessor).`rdi$isPaused`()

    fun clearLevel(minecraft: Minecraft) {
        minecraft.clearLevel(GenericDirtMessageScreen(Component.translatable("menu.savingLevel")))
    }

    fun openWorld(minecraft: Minecraft, directory: Path, onFailure: () -> Unit) {
        val flows = WorldOpenFlows(minecraft, LevelStorageSource.createDefault(directory))
        val back = object : Screen(Component.literal("无法打开房间")) {
            override fun init() {
                if (opening === onFailure) failOpening()
            }
        }
        opening = onFailure
        try {
            flows.loadLevel(back, DmWorldCache.WORLD_NAME)
        } catch (error: Throwable) {
            opening = null
            throw error
        }
    }

    fun onScreenChanged(screen: Screen?) {
        if (screen is TitleScreen || screen is DisconnectedScreen) failOpening()
    }

    private fun failOpening() {
        val failed = opening ?: return
        opening = null
        failed()
    }

    fun onLoggingIn() {
        opening = null
    }

    fun connect(parent: Screen, target: DmJoinTarget) {
        val minecraft = Minecraft.getInstance()
        if (minecraft.screen is ConnectScreen) return
        val server = DmServerData(target.name, target.address, target.routePort, target.hostId, target.joinTicket)
        val address = ServerAddress(target.host, target.port)
        ConnectScreen.startConnecting(
            parent,
            minecraft,
            address,
            server,
            false,
        )
        val screen = minecraft.screen as? ConnectScreen ?: return
        DmParticipantSession.expect(target, server, parent, screen, address)
    }

    fun signedIn(minecraft: Minecraft, data: ServerData): Boolean =
        minecraft.currentServer === data && data is DmServerData && data.ticketUsed

    fun copyable(style: Style, value: String, hint: String): Style =
        style.withClickEvent(ClickEvent(ClickEvent.Action.COPY_TO_CLIPBOARD, value))
            .withHoverEvent(HoverEvent(HoverEvent.Action.SHOW_TEXT, Component.literal(hint)))
}

/** A connection attempt owns the route and one-shot ticket, even when DNS and TCP run asynchronously. */
class DmServerData(
    name: String,
    address: String,
    val routePort: Int,
    val hostId: UUID,
    joinTicket: String,
) : ServerData(name, address, false) {
    private val ticket = AtomicReference<String?>(joinTicket)
    internal val ticketUsed: Boolean get() = ticket.get() == null
    fun takeJoinTicket(): String? = ticket.getAndSet(null)
}
