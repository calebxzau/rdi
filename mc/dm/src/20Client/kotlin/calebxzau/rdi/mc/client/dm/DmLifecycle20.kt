package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.ipc.GameIpc
import com.mojang.brigadier.CommandDispatcher
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.server.IntegratedServer
import net.minecraft.commands.CommandSourceStack
import net.minecraft.commands.Commands
import net.minecraft.network.Connection
import net.minecraft.network.chat.Component
import net.minecraft.server.MinecraftServer
import org.slf4j.LoggerFactory

/** Shared 1.20.1 hooks, including window close and integrated-server shutdown. */
object DmLifecycle20 {
    private val logger = LoggerFactory.getLogger(DmLifecycle20::class.java)
    private val marking = System.getProperty("rdi.syncChunkMarking") == "true"
    private val enabled by lazy { !marking && DmUi.isEnabled() }
    private var dmShutdown = false

    @JvmStatic
    fun useLegacyHost(): Boolean = !marking && DmUi.useLegacyHost() && !enabled

    @JvmStatic
    fun joinButton(parent: Screen): Button.Builder? {
        if (!enabled) return null
        val launch = DmAutoOpenService.launch
        return Button.builder(Component.literal(launch?.label ?: "加入房间")) {
            val screen = launch?.screen(parent) ?: DmJoinScreen(parent)
            Minecraft.getInstance().setScreen(screen)
        }
    }

    fun registerCommands(dispatcher: CommandDispatcher<CommandSourceStack>) {
        if (!enabled) return
        DmLifecycle.hostCommandBranch(marking)?.let { dispatcher.register(Commands.literal("rdi").then(it)) }
    }

    fun onServerStart(server: MinecraftServer) {
        if (enabled) DmLifecycle.onServerAboutToStart(server)
    }

    fun onLoggingIn(connection: Connection) {
        if (!enabled) return
        if (connection.isMemoryConnection) DmGame.onLoggingIn()
        DmLifecycle.onLoggingIn(connection, marking)
    }

    @JvmStatic
    fun onLoggingOut(connection: Connection) {
        if (!enabled) return
        if (DmIpc.hosting() && !connection.isMemoryConnection) return
        DmLifecycle.onLoggingOut(connection)
    }

    fun onClientTick() {
        if (enabled) DmLifecycle.onClientTick(marking)
    }

    @JvmStatic
    fun onScreenChanged(screen: Screen?) {
        if (!enabled) return
        DmGame.onScreenChanged(screen)
        if (screen is TitleScreen) DmLifecycle.onTitleOpening()
    }

    @JvmStatic
    fun beforeClearLevel() {
        if (enabled && DmIpc.hosting()) DmLifecycle.leaveWorld()
    }

    @JvmStatic
    fun beginShutdown() {
        dmShutdown = enabled && DmIpc.hosting()
        if (dmShutdown) {
            DmLifecycle.onGameShuttingDown()
        } else {
            if (enabled) DmLifecycle.stopClientFlows()
            GameIpc.progress("saving_world", "not_applicable", 0)
        }
    }

    @JvmStatic
    fun finishShutdown() {
        if (!dmShutdown) GameIpc.progress("finished", "not_applicable", 0)
    }

    @JvmStatic
    fun onServerStopping(server: MinecraftServer) {
        val session = DmStrictCaptureGuard.session(server) ?: return
        if (!enabled || server !is IntegratedServer || !DmHostService.isLeaving(server)) return
        if (session.health.stopFailed) return
        runCatching { DmLifecycle.onServerStopping(server) }.onFailure { error ->
            logger.error("Failed to prepare final DM checkpoint", error)
            session.health.stopFailed = true
        }
    }

    @JvmStatic
    fun onServerStopped(server: MinecraftServer) {
        if (DmStrictCaptureGuard.session(server) == null || server !is IntegratedServer) return
        runCatching {
            if (DmHostService.isLeaving(server)) {
                DmLifecycle.onServerStopped(server)
            } else {
                DmStrictCaptureGuard.end(server)
                DmHostService.abortStoppedHost(server)
            }
        }.onFailure { logger.error("Failed to clean up DM session", it) }
    }
}
