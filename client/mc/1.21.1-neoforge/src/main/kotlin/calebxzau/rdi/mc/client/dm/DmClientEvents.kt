package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.syncchunk.SyncChunkIntegratedNeoForge
import calebxzau.rdi.mc.zstdcodec.v21.ZstdStreamActivation21
import calebxzhou.rdi.mc.server.network.RServerBatching
import calebxzhou.rdi.mc.server.network.RServerPacketRefs
import calebxzhou.rdi.mc.server.network.RServerZlibTail
import net.minecraft.commands.CommandSourceStack
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.server.IntegratedServer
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
import net.neoforged.neoforge.event.server.ServerAboutToStartEvent
import net.neoforged.neoforge.event.server.ServerStoppedEvent
import net.neoforged.neoforge.event.server.ServerStoppingEvent
import net.neoforged.neoforge.event.tick.ServerTickEvent

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
class DmClientEvents {
    companion object {
        fun hostCommandBranch(): com.mojang.brigadier.builder.LiteralArgumentBuilder<CommandSourceStack>? =
            DmLifecycle.hostCommandBranch(SyncChunkIntegratedNeoForge.marking, clientCommand = true)

        @SubscribeEvent
        @JvmStatic
        fun onServerAboutToStart(event: ServerAboutToStartEvent) =
            DmLifecycle.onServerAboutToStart(event.server)

        @SubscribeEvent
        @JvmStatic
        fun onLoggingIn(event: ClientPlayerNetworkEvent.LoggingIn) =
            DmLifecycle.onLoggingIn(event.connection, SyncChunkIntegratedNeoForge.marking)

        @SubscribeEvent
        @JvmStatic
        fun onLoggingOut(event: ClientPlayerNetworkEvent.LoggingOut) = DmLifecycle.onLoggingOut(event.connection)

        @SubscribeEvent
        @JvmStatic
        fun onServerStopping(event: ServerStoppingEvent) = DmLifecycle.onServerStopping(event.server)

        @SubscribeEvent
        @JvmStatic
        fun onServerStopped(event: ServerStoppedEvent) = DmLifecycle.onServerStopped(event.server)

        @SubscribeEvent
        @JvmStatic
        fun onGameShuttingDown(@Suppress("UNUSED_PARAMETER") event: GameShuttingDownEvent) =
            DmLifecycle.onGameShuttingDown()

        @SubscribeEvent
        @JvmStatic
        fun onClientTick(@Suppress("UNUSED_PARAMETER") event: ClientTickEvent.Post) =
            DmLifecycle.onClientTick(SyncChunkIntegratedNeoForge.marking)

        @SubscribeEvent
        @JvmStatic
        fun onScreenOpening(event: ScreenEvent.Opening) {
            if (event.newScreen is TitleScreen) DmLifecycle.onTitleOpening()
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
            DmWorldCheckpointService.onServerTickPost(event.server)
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
    }
}
