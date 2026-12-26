package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.syncchunk.SyncChunkIntegratedNeoForge
import calebxzau.rdi.mc.zstdcodec.v21.ZstdStreamActivation21
import calebxzhou.rdi.mc.server.network.RServerBatching
import calebxzhou.rdi.mc.server.network.RServerPacketRefs
import calebxzhou.rdi.mc.server.network.RServerZlibTail
import net.minecraft.commands.CommandSourceStack
import net.minecraft.commands.Commands
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.chat.Component
import net.minecraft.server.level.ServerLevel
import net.minecraft.server.level.ServerPlayer
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.client.event.ClientPlayerNetworkEvent
import net.neoforged.neoforge.client.event.ClientTickEvent
import net.neoforged.neoforge.client.event.ScreenEvent
import net.neoforged.neoforge.event.GameShuttingDownEvent
import net.neoforged.neoforge.event.TagsUpdatedEvent
import net.neoforged.neoforge.event.entity.player.PlayerEvent
import net.neoforged.neoforge.event.level.ChunkEvent
import net.neoforged.neoforge.event.level.LevelEvent
import net.neoforged.neoforge.event.server.ServerStoppedEvent
import net.neoforged.neoforge.event.server.ServerStoppingEvent
import net.neoforged.neoforge.event.tick.ServerTickEvent
import org.slf4j.LoggerFactory

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
class DmClientEvents {
    companion object {
        private val logger = LoggerFactory.getLogger(DmClientEvents::class.java)

        fun hostCommandBranch(): com.mojang.brigadier.builder.LiteralArgumentBuilder<CommandSourceStack>? {
            if (SyncChunkIntegratedNeoForge.marking) return null
            DmConfig.fromSystemProperty().onFailure { error ->
                logger.error("Invalid rdi.dm.server; DM commands disabled", error)
            }.getOrNull() ?: return null
            return Commands.literal("host")
                .then(Commands.literal("create").executes { context ->
                    val result = DmHostCreationService.create()
                    result.onFailure { context.source.sendFailure(Component.literal(it.message ?: "无法创建房间")) }
                    result.onSuccess { context.source.sendSuccess({ Component.literal("房间创建中") }, false) }
                    if (result.isSuccess) 1 else 0
                })
                .then(Commands.literal("status").executes { context ->
                    context.source.sendSuccess({ DmHostService.status() }, false)
                    1
                })
        }

        @SubscribeEvent
        @JvmStatic
        fun onServerAboutToStart(event: net.neoforged.neoforge.event.server.ServerAboutToStartEvent) {
            val server = event.server as? IntegratedServer ?: return
            val root = server.getWorldPath(net.minecraft.world.level.storage.LevelResource.ROOT).toAbsolutePath().normalize()
            val hosting = Minecraft.getInstance().gameDirectory.toPath().toAbsolutePath().normalize().resolve("rdi/dm/hosting")
            if (root.parent?.parent == hosting && root.fileName.toString() == DmWorldCache.WORLD_NAME) {
                DmStrictCaptureGuard.begin(server)
            }
        }

        @SubscribeEvent
        @JvmStatic
        fun onLoggingIn(event: ClientPlayerNetworkEvent.LoggingIn) {
            if (SyncChunkIntegratedNeoForge.marking) return
            onClientThread {
                DmParticipantSession.onLoggingIn(Minecraft.getInstance(), event.connection)
                DmHostService.autoStartIfAssociated()
            }
        }

        @SubscribeEvent
        @JvmStatic
        fun onLoggingOut(event: ClientPlayerNetworkEvent.LoggingOut) {
            onClientThread {
                DmParticipantSession.onLoggingOut(Minecraft.getInstance(), event.connection)
                leaveWorld()
            }
        }

        // Closing the window fires GameShuttingDown before LoggingOut. Minecraft waits for the
        // integrated server thread, so keep the host connected until onServerStopped finishes.
        private fun leaveWorld() {
            DmHostCreationService.cancel()
            if (!DmHostService.beginLeaving()) {
                DmWorldCheckpointService.stop()
                DmHostService.stop()
            }
        }

        /** Runs after the main loop ends, while players are still online and before anything is saved. */
        @SubscribeEvent
        @JvmStatic
        fun onServerStopping(event: ServerStoppingEvent) {
            val server = event.server as? IntegratedServer ?: return
            DmIpc.progress("saving_world")
            if (!DmHostService.isLeaving(server)) return
            DmHostService.announceLeaving(server)
            DmWorldCheckpointService.prepareFinal(server)
        }

        /** Runs once the world is fully saved; the game keeps showing its saving screen until this returns. */
        @SubscribeEvent
        @JvmStatic
        fun onServerStopped(event: ServerStoppedEvent) {
            val server = event.server as? IntegratedServer ?: return
            try {
                if (DmHostService.isLeaving(server)) {
                    DmWorldCheckpointService.runFinal(server)
                    DmHostService.finishLeaving(server)
                } else {
                    DmIpc.progress("finished", if (DmIpc.hosting()) "unknown" else "not_applicable")
                }
            } finally {
                DmStrictCaptureGuard.end(server)
            }
        }

        @SubscribeEvent
        @JvmStatic
        fun onGameShuttingDown(@Suppress("UNUSED_PARAMETER") event: GameShuttingDownEvent) {
            onClientThread {
                val mc = Minecraft.getInstance()
                if (mc.singleplayerServer != null || DmIpc.hosting()) DmIpc.progress("saving_world")
                else DmIpc.progress("finished", "not_applicable")
                DmParticipantSession.stop()
                DmTakeoverService.cancel()
                DmIpc.leaveInactive()
                leaveWorld()
            }
        }

        @SubscribeEvent
        @JvmStatic
        fun onClientTick(@Suppress("UNUSED_PARAMETER") event: ClientTickEvent.Post) {
            onClientThread {
                DmHostCreationService.onTick()
                DmHostService.onTick()
                if (!SyncChunkIntegratedNeoForge.marking) DmAutoOpenService.startIfPending()
            }
        }

        @SubscribeEvent
        @JvmStatic
        fun onScreenOpening(event: ScreenEvent.Opening) {
            if (event.newScreen is TitleScreen) {
                DmIpc.leaveInactive()
                DmParticipantSession.onTitle()
                DmParticipantSession.recordStartup()
            }
        }

        @SubscribeEvent
        @JvmStatic
        fun onChunkUnload(event: ChunkEvent.Unload) {
            val level = event.level as? ServerLevel ?: return
            DmWorldCheckpointService.onChunkUnload(level, event.chunk.pos)
        }

        @SubscribeEvent
        @JvmStatic
        fun onLevelUnload(event: LevelEvent.Unload) {
            if (event.level is ServerLevel) DmWorldCheckpointService.invalidateTerrain()
        }

        @SubscribeEvent
        @JvmStatic
        fun onTagsUpdated(event: TagsUpdatedEvent) {
            if (event.updateCause == TagsUpdatedEvent.UpdateCause.SERVER_DATA_LOAD) DmWorldCheckpointService.invalidateTerrain()
        }

        @SubscribeEvent
        @JvmStatic
        fun onServerTickPost(event: ServerTickEvent.Post) {
            DmWorldCheckpointService.onServerTickPost(event)
            if (event.server is IntegratedServer) RServerBatching.flushAtTickEnd(event.server)
        }

        /**
         * Guests of the host's own world get the same network extensions as on dedicated hosts, in the server mod's
         * order: zstd stream, batching, packet references, zlib tails. The host's own connection is skipped.
         */
        @SubscribeEvent
        @JvmStatic
        fun onPlayerLoggedIn(event: PlayerEvent.PlayerLoggedInEvent) {
            val player = event.entity as? ServerPlayer ?: return
            if (player.server !is IntegratedServer) return
            ZstdStreamActivation21.activate(player.connection.connection, player.gameProfile.name)
            RServerBatching.onPlayerJoined(player)
            RServerPacketRefs.onPlayerJoined(player)
            RServerZlibTail.onPlayerJoined(player)
        }

        @SubscribeEvent
        @JvmStatic
        fun onPlayerLoggedOut(event: PlayerEvent.PlayerLoggedOutEvent) {
            (event.entity as? ServerPlayer)?.let(DmWorldCheckpointService::onPlayerLoggedOut)
        }

        private fun onClientThread(action: () -> Unit) {
            val minecraft = Minecraft.getInstance()
            if (minecraft.isSameThread()) action() else minecraft.execute(Runnable { action() })
        }
    }
}
