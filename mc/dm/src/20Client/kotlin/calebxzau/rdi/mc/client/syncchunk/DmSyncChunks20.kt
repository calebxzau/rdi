package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.dm.DmHostService
import calebxzau.rdi.mc.client.dm.DmHttpClient
import calebxzau.rdi.mc.client.dm.DmSyncUi
import calebxzau.rdi.mc.syncchunk.SyncChunkList
import calebxzau.rdi.mc.syncchunk.client.SyncChunkClientState
import com.mojang.brigadier.CommandDispatcher
import net.minecraft.client.Minecraft
import net.minecraft.client.server.IntegratedServer
import net.minecraft.commands.CommandSourceStack
import net.minecraft.network.Connection
import net.minecraft.server.level.ServerPlayer

internal object DmSyncChunks20 {
    fun registerCommands(dispatcher: CommandDispatcher<CommandSourceStack>) {
        DmSyncChunkCommands.register(dispatcher) { server, id ->
            val session = (server as? IntegratedServer)?.let(DmHostService::joinSession)
                ?: return@register Result.failure(IllegalStateException("房间连接已变化"))
            DmHttpClient(session.config).memberName(session.hostId, id)
        }
    }

    fun showLocalList(player: ServerPlayer, list: SyncChunkList): Boolean {
        if (!player.connection.connection.isMemoryConnection) return false
        val minecraft = Minecraft.getInstance()
        val server = player.server
        minecraft.execute {
            if (minecraft.singleplayerServer === server && minecraft.player?.uuid == player.uuid) {
                minecraft.connection?.connection?.let { SyncChunkClientState.replace(it, list) }
            }
        }
        return true
    }

    fun showBuildCount(connection: Connection, count: Int) {
        if (count >= 0) DmSyncUi.showBuildCount(connection, count)
    }
}
