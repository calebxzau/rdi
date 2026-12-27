package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.syncchunk.SyncChunkList
import calebxzau.rdi.mc.syncchunk.network.RSyncChunksPayload
import net.minecraft.client.multiplayer.ClientPacketListener
import net.minecraft.server.level.ServerPlayer
import net.neoforged.neoforge.network.PacketDistributor

internal object DmSyncChunkNetwork {
    fun sendList(player: ServerPlayer, list: SyncChunkList) {
        PacketDistributor.sendToPlayer(player, RSyncChunksPayload.of(list))
    }

    fun requestBuildCount(listener: ClientPacketListener): Boolean {
        if (!listener.hasChannel(DmBuildCount.TYPE)) return false
        PacketDistributor.sendToServer(DmBuildCount(0))
        return true
    }
}
