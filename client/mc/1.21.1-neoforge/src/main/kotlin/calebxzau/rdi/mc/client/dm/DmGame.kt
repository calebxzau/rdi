package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.ConnectScreen
import net.minecraft.client.gui.screens.GenericMessageScreen
import net.minecraft.client.gui.screens.Screen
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

internal fun Minecraft.dmAccountId(): UUID = user.profileId

typealias DmScreen = Screen

internal object DmGame {
    const val layout = "1.21.1"
    const val requiresLauncher = false

    fun serverPaused(server: IntegratedServer): Boolean = server.isPaused

    fun clearLevel(minecraft: Minecraft) {
        minecraft.disconnect(GenericMessageScreen(Component.translatable("menu.savingLevel")))
    }

    fun signedIn(minecraft: Minecraft, data: ServerData): Boolean = minecraft.currentServer === data && data is DmServerData && data.ticketUsed

    fun openWorld(minecraft: Minecraft, directory: Path, onFailure: () -> Unit) {
        WorldOpenFlows(minecraft, LevelStorageSource.createDefault(directory))
            .openWorld(DmWorldCache.WORLD_NAME) { onFailure() }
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
            null,
        )
        val screen = minecraft.screen as? ConnectScreen ?: return
        DmParticipantSession.expect(target, server, parent, screen, address)
    }

    fun copyable(style: Style, value: String, hint: String): Style =
        style.withClickEvent(ClickEvent(ClickEvent.Action.COPY_TO_CLIPBOARD, value))
            .withHoverEvent(HoverEvent(HoverEvent.Action.SHOW_TEXT, Component.literal(hint)))
}

/** Carries the logical port through the login attempt, including asynchronous DNS and TCP setup. */
class DmServerData(name: String, address: String, val routePort: Int, val hostId: UUID, joinTicket: String) :
    ServerData(name, address, ServerData.Type.OTHER) {
    private val ticket = java.util.concurrent.atomic.AtomicReference<String?>(joinTicket)
    internal val ticketUsed: Boolean get() = ticket.get() == null
    fun takeJoinTicket(): String? = ticket.getAndSet(null)
}
