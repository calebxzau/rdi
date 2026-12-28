package calebxzau.rdi.mc.client.dm

import com.mojang.brigadier.builder.LiteralArgumentBuilder
import net.minecraft.client.Minecraft
import net.minecraft.client.server.IntegratedServer
import net.minecraft.commands.CommandSourceStack
import net.minecraft.commands.Commands
import net.minecraft.network.Connection
import net.minecraft.network.chat.Component
import net.minecraft.server.MinecraftServer
import net.minecraft.world.level.storage.LevelResource

/** Client and integrated-server entry points shared by the loader integrations. */
object DmLifecycle {
    fun hostCommandBranch(marking: Boolean, clientCommand: Boolean = false): LiteralArgumentBuilder<CommandSourceStack>? {
        if (marking || !DmUi.isEnabled()) return null
        return Commands.literal("host")
            .requires { source ->
                clientCommand || (source.server is IntegratedServer &&
                    (source.entity as? net.minecraft.server.level.ServerPlayer)?.connection?.connection?.isMemoryConnection == true)
            }
            .then(Commands.literal("create").executes { context ->
                onClientThread {
                    val game = Minecraft.getInstance()
                    if (clientCommand || game.singleplayerServer === context.source.server) {
                        val message = DmHostCreationService.create().fold(
                            { "房间创建中" }, { it.message ?: "无法创建房间" }
                        )
                        game.player?.displayClientMessage(Component.literal(message), false)
                    }
                }
                1
            })
            .then(Commands.literal("status").executes { context ->
                onClientThread {
                    val game = Minecraft.getInstance()
                    if (clientCommand || game.singleplayerServer === context.source.server) {
                        game.player?.displayClientMessage(DmHostService.status(), false)
                    }
                }
                1
            })
    }

    fun onServerAboutToStart(server: MinecraftServer) {
        if (server !is IntegratedServer) return
        val root = server.getWorldPath(LevelResource.ROOT).toAbsolutePath().normalize()
        val hosting = Minecraft.getInstance().gameDirectory.toPath().toAbsolutePath().normalize().resolve("rdi/dm/hosting")
        if (root.parent?.parent == hosting && root.fileName.toString() == DmWorldCache.WORLD_NAME) {
            DmStrictCaptureGuard.begin(server)
        }
    }

    fun onLoggingIn(connection: Connection, marking: Boolean) {
        if (marking) return
        onClientThread {
            DmParticipantSession.onLoggingIn(Minecraft.getInstance(), connection)
            DmHostService.autoStartIfAssociated()
        }
    }

    fun onLoggingOut(connection: Connection?) {
        onClientThread {
            DmParticipantSession.onLoggingOut(Minecraft.getInstance(), connection)
            leaveWorld()
        }
    }

    // Keep the host connected while Minecraft waits for the integrated server's final save.
    internal fun leaveWorld() {
        DmHostCreationService.cancel()
        if (!DmHostService.beginLeaving()) {
            DmWorldCheckpointService.stop()
            DmHostService.stop()
        }
    }

    /** Call after the main loop, while players are still online and before the final save. */
    fun onServerStopping(server: MinecraftServer) {
        if (server !is IntegratedServer) return
        DmIpc.progress("saving_world")
        if (!DmHostService.isLeaving(server)) return
        DmHostService.announceLeaving(server)
        DmWorldCheckpointService.prepareFinal(server)
    }

    /** Call once the integrated server finishes saving, before releasing the game's saving screen. */
    fun onServerStopped(server: MinecraftServer) {
        if (server !is IntegratedServer) return
        try {
            if (DmHostService.isLeaving(server)) {
                try {
                    DmWorldCheckpointService.runFinal(server)
                } finally {
                    DmHostService.finishLeaving(server)
                }
            } else {
                DmIpc.progress("finished", if (DmIpc.hosting()) "unknown" else "not_applicable")
            }
        } finally {
            DmStrictCaptureGuard.end(server)
        }
    }

    fun onGameShuttingDown() {
        onClientThread {
            val minecraft = Minecraft.getInstance()
            if (minecraft.singleplayerServer != null || DmIpc.hosting()) DmIpc.progress("saving_world")
            else DmIpc.progress("finished", "not_applicable")
            stopClientFlows()
        }
    }

    internal fun stopClientFlows() {
        DmParticipantSession.stop()
        DmTakeoverService.cancel()
        DmIpc.leaveInactive()
        leaveWorld()
    }

    fun onClientTick(marking: Boolean) {
        onClientThread {
            DmHostCreationService.onTick()
            DmHostService.onTick()
            if (!marking) DmAutoOpenService.startIfPending()
        }
    }

    fun onTitleOpening() {
        DmIpc.leaveInactive()
        DmParticipantSession.onTitle()
        DmParticipantSession.recordStartup()
    }

    private fun onClientThread(action: () -> Unit) {
        val minecraft = Minecraft.getInstance()
        if (minecraft.isSameThread()) action() else minecraft.execute(Runnable { action() })
    }
}
