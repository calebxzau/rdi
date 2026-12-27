package calebxzau.rdi.mc.client.syncchunk

import calebxzau.mc.common2021.RdiBatchChannel
import calebxzau.mc.common2021.RdiPacketRefChannel
import calebxzau.mc.common2021.RdiZstdStreamChannel
import calebxzau.rdi.mc.client.dm.DmPacketExtensions20
import calebxzau.rdi.mc.syncchunk.SyncChunkList
import calebxzau.rdi.mc.v20.forge.syncchunk.SyncChunkChannel
import calebxzau.rdi.mc.zstdcodec.ZstdInboundPreparation
import net.minecraft.client.multiplayer.ClientPacketListener
import net.minecraft.resources.ResourceLocation
import net.minecraft.server.level.ServerPlayer
import net.minecraftforge.common.MinecraftForge
import net.minecraftforge.common.util.FakePlayer
import net.minecraftforge.event.RegisterCommandsEvent
import net.minecraftforge.event.TickEvent
import net.minecraftforge.event.entity.player.PlayerEvent
import net.minecraftforge.event.level.BlockEvent
import net.minecraftforge.eventbus.api.EventPriority
import net.minecraftforge.eventbus.api.SubscribeEvent
import net.minecraftforge.network.NetworkDirection
import net.minecraftforge.network.NetworkRegistry
import net.minecraftforge.network.PacketDistributor

internal object DmSyncChunkNetwork {
    private val channel = NetworkRegistry.newSimpleChannel(
        ResourceLocation.fromNamespaceAndPath("rdi", "dm_build_count"),
        { "1" },
        NetworkRegistry.acceptMissingOr("1"),
        NetworkRegistry.acceptMissingOr("1"),
    )
    private class Request
    private class Count(val value: Int)

    fun register() {
        channel.messageBuilder(Request::class.java, 0, NetworkDirection.PLAY_TO_SERVER)
            .encoder { _, _ -> }
            .decoder { Request() }
            .consumerMainThread { _, context ->
                val player = context.get().sender ?: return@consumerMainThread
                val count = SyncChunkService.suggestionCount(player) ?: return@consumerMainThread
                channel.send(PacketDistributor.PLAYER.with { player }, Count(count))
            }.add()
        channel.messageBuilder(Count::class.java, 1, NetworkDirection.PLAY_TO_CLIENT)
            .encoder { message, buffer -> buffer.writeVarInt(message.value) }
            .decoder { Count(it.readVarInt()) }
            .consumerMainThread { message, context ->
                DmSyncChunks20.showBuildCount(context.get().networkManager, message.value)
            }.add()
        MinecraftForge.EVENT_BUS.register(Events)
    }

    fun sendList(player: ServerPlayer, list: SyncChunkList) {
        if (DmSyncChunks20.showLocalList(player, list)) return
        if (SyncChunkChannel.isRemotePresent(player.connection.connection)) SyncChunkChannel.send(player, list)
    }

    fun requestBuildCount(listener: ClientPacketListener): Boolean {
        if (!channel.isRemotePresent(listener.connection)) return false
        channel.sendToServer(Request())
        return true
    }

    object Events {
        @SubscribeEvent
        fun registerCommands(event: RegisterCommandsEvent) {
            if (!SyncChunkIntegratedForge.MARKING) DmSyncChunks20.registerCommands(event.dispatcher)
        }

        @SubscribeEvent
        fun onJoin(event: PlayerEvent.PlayerLoggedInEvent) {
            val player = event.entity as? ServerPlayer ?: return
            SyncChunkService.onJoin(player)
            val connection = player.connection.connection
            if (connection.isMemoryConnection) return
            var accepted = 0
            if (RdiBatchChannel.isRemotePresent(connection)) accepted = accepted or ZstdInboundPreparation.BATCH
            if (RdiZstdStreamChannel.isRemotePresent(connection)) accepted = accepted or ZstdInboundPreparation.STREAM
            if (RdiPacketRefChannel.isRemotePresent(connection)) accepted = accepted or ZstdInboundPreparation.REFERENCES
            DmPacketExtensions20.onJoin(player, accepted, streamStarted = false)
        }

        @SubscribeEvent
        fun onTick(event: TickEvent.ServerTickEvent) {
            if (event.phase == TickEvent.Phase.END) DmPacketExtensions20.flushAtTickEnd(event.server)
        }

        @SubscribeEvent(priority = EventPriority.LOWEST)
        fun onPlace(event: BlockEvent.EntityPlaceEvent) {
            val player = event.entity as? ServerPlayer ?: return
            if (player is FakePlayer || player.serverLevel() !== event.level || !SyncChunkService.isDmHost(player)) return
            val snapshots = if (event is BlockEvent.EntityMultiPlaceEvent) event.replacedBlockSnapshots else listOf(event.blockSnapshot)
            for (snapshot in snapshots) {
                SyncChunkService.recordPlacement(player, snapshot.pos, snapshot.replacedBlock, snapshot.currentBlock)
            }
        }
    }
}
