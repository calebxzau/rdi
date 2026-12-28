package calebxzau.rdi.mc.client.chunkcache

import calebxzau.rdi.mc.chunkcache.network.ChunkCacheChannel
import calebxzau.rdi.mc.chunkcache.network.ChunkCachePayload
import calebxzau.rdi.mc.server.chunkcache.ChunkCacheServerService
import calebxzau.rdi.mc.client.dm.DmJoinGate
import net.minecraft.server.level.ServerPlayer
import net.minecraft.client.Minecraft
import net.minecraft.client.multiplayer.ClientPacketListener

/**
 * A single optional registration dispatches to the appropriate logical side. Handlers run on the game
 * thread in order with vanilla packets, so the current connection is the listener a message belongs to.
 */
object ChunkCacheClientNetwork : ChunkCacheCompat.Transport {
    @JvmStatic
    fun register() {
        ChunkCacheCompat.transport = this
        ChunkCacheServerService.transport = object : ChunkCacheServerService.Transport {
            override fun isRemotePresent(player: ServerPlayer) = DmJoinGate.isHosting(player.server) &&
                !player.connection.connection.isMemoryConnection && ChunkCacheChannel.isRemotePresent(player.connection.connection)
            override fun isWarmupRemotePresent(player: ServerPlayer) = ChunkCacheChannel.isWarmupRemotePresent(player.connection.connection)
            override fun sendToPlayer(player: ServerPlayer, payload: ChunkCachePayload) = ChunkCacheChannel.sendToPlayer(player, payload)
            override fun toClientPacket(payload: ChunkCachePayload) = ChunkCacheChannel.toClientPacket(payload)
        }
        ChunkCacheChannel.register { payload, context ->
            val player = context.sender
            if (player != null) {
                if (DmJoinGate.isHosting(player.server) && player.server.playerList.getPlayer(player.uuid) === player) {
                    ChunkCacheServerService.receive(player, payload)
                }
            } else {
                Minecraft.getInstance().connection?.takeIf { it.connection === context.networkManager }
                    ?.let { ChunkCacheCompat.receive(it, payload) }
            }
        }
    }

    override fun sendToServer(payload: ChunkCachePayload) = ChunkCacheChannel.sendToServer(payload)

    override fun canReportPause(listener: ClientPacketListener) = ChunkCacheChannel.isStatusRemotePresent(listener.connection)
}
