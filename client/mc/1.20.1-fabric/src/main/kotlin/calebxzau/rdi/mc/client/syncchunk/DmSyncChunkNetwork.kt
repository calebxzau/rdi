package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.dm.DmHostService
import calebxzau.rdi.mc.syncchunk.SyncChunkList
import calebxzau.rdi.mc.syncchunk.SyncChunkListCodec
import calebxzau.rdi.mc.syncchunk.client.SyncChunkClientCommands
import calebxzau.rdi.mc.syncchunk.client.SyncChunkClientState
import calebxzau.rdi.mc.v20.fabric.syncchunk.SyncChunkIntegratedFabric
import net.fabricmc.fabric.api.client.command.v2.ClientCommandManager
import net.fabricmc.fabric.api.client.command.v2.ClientCommandRegistrationCallback
import net.fabricmc.fabric.api.client.networking.v1.ClientPlayConnectionEvents
import net.fabricmc.fabric.api.client.networking.v1.ClientPlayNetworking
import net.fabricmc.fabric.api.command.v2.CommandRegistrationCallback
import net.fabricmc.fabric.api.networking.v1.PacketByteBufs
import net.fabricmc.fabric.api.networking.v1.ServerPlayNetworking
import net.minecraft.client.Minecraft
import net.minecraft.client.multiplayer.ClientPacketListener
import net.minecraft.network.Connection
import net.minecraft.resources.ResourceLocation
import net.minecraft.server.level.ServerPlayer
import org.slf4j.LoggerFactory

internal object DmSyncChunkNetwork {
    private val logger = LoggerFactory.getLogger(DmSyncChunkNetwork::class.java)
    private val chunks = ResourceLocation("rdi", "sync_chunks")
    private val buildCount = ResourceLocation("rdi", "dm_build_count")

    fun register() {
        if (SyncChunkIntegratedFabric.marking) return
        CommandRegistrationCallback.EVENT.register { dispatcher, _, _ ->
            DmSyncChunks20.registerCommands(dispatcher)
        }
        ClientCommandRegistrationCallback.EVENT.register { dispatcher, _ ->
            dispatcher.register(
                ClientCommandManager.literal("syncchunk")
                    .then(ClientCommandManager.literal("show").executes { context ->
                        SyncChunkClientCommands.toggleShow(::supportsOutlines, context.source::sendFeedback, context.source::sendError)
                    })
                    .then(ClientCommandManager.literal("here").executes { context ->
                        SyncChunkClientCommands.toggleHere(context.source::sendFeedback)
                    }),
            )
        }
        ClientPlayConnectionEvents.DISCONNECT.register { listener, _ ->
            SyncChunkClientState.clear(listener.connection)
        }
        ClientPlayNetworking.registerGlobalReceiver(chunks) { client, handler, buffer, _ ->
            SyncChunkListCodec.read(buffer).onSuccess { list ->
                client.execute {
                    if (client.connection === handler) SyncChunkClientState.replace(handler.connection, list)
                }
            }.onFailure { logger.warn("Rejected a malformed DM sync chunk list", it) }
        }
        ServerPlayNetworking.registerGlobalReceiver(buildCount) { server, player, _, buffer, _ ->
            if (buffer.isReadable) return@registerGlobalReceiver
            server.execute {
                if (server.playerList.getPlayer(player.uuid) !== player) return@execute
                val count = SyncChunkService.suggestionCount(player) ?: return@execute
                ServerPlayNetworking.send(player, buildCount, PacketByteBufs.create().writeVarInt(count))
            }
        }
        ClientPlayNetworking.registerGlobalReceiver(buildCount) { client, handler, buffer, _ ->
            val count = runCatching { buffer.readVarInt() }.getOrElse { error ->
                logger.warn("Rejected a malformed DM build count", error)
                return@registerGlobalReceiver
            }
            if (!buffer.isReadable) client.execute { DmSyncChunks20.showBuildCount(handler.connection, count) }
        }
    }

    private fun supportsOutlines(connection: Connection): Boolean =
        if (connection.isMemoryConnection) {
            Minecraft.getInstance().singleplayerServer?.let { DmHostService.hostedRoom(it) } != null
        } else {
            ClientPlayNetworking.canSend(buildCount)
        }

    fun requestBuildCount(listener: ClientPacketListener): Boolean {
        if (listener !== Minecraft.getInstance().connection || !ClientPlayNetworking.canSend(buildCount)) return false
        ClientPlayNetworking.send(buildCount, PacketByteBufs.empty())
        return true
    }

    fun sendList(player: ServerPlayer, list: SyncChunkList) {
        if (DmSyncChunks20.showLocalList(player, list) || !ServerPlayNetworking.canSend(player, chunks)) return
        val body = PacketByteBufs.create()
        SyncChunkListCodec.write(list, body)
        ServerPlayNetworking.send(player, chunks, body)
    }
}
