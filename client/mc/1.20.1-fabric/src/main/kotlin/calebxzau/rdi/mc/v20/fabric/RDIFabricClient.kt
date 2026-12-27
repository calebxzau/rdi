package calebxzau.rdi.mc.v20.fabric

import calebxzau.rdi.mc.client.dm.DmIpc
import calebxzau.rdi.mc.client.dm.DmLifecycle20
import calebxzau.rdi.mc.client.dm.DmWorldCheckpointService
import calebxzau.rdi.mc.v20.fabric.mcp.FabricMcpGame
import calebxzau.rdi.mc.v20.fabric.network.DmFabricNetwork
import calebxzhou.rdi.mc.common.RDI
import calebxzau.rdi.mc.ipc.GameIpc
import calebxzau.rdi.mc.client.chunkcache.ClientRegionZstd
import calebxzau.rdi.mc.v20.fabric.network.FabricChunkCacheClient
import calebxzau.rdi.mc.v20.fabric.network.FabricPacketExtensionsClient
import calebxzau.rdi.mc.zstdcodec.ZstdCompressionPipeline
import calebxzau.rdi.mc.v20.fabric.network.FabricRoomNetworking
import calebxzau.rdi.mc.v20.fabric.syncchunk.SyncChunkIntegratedFabric
import net.fabricmc.api.ClientModInitializer
import net.fabricmc.fabric.api.client.event.lifecycle.v1.ClientTickEvents
import net.fabricmc.fabric.api.client.networking.v1.ClientPlayConnectionEvents
import net.fabricmc.fabric.api.command.v2.CommandRegistrationCallback
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerChunkEvents
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerLifecycleEvents
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerTickEvents
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerWorldEvents
import net.fabricmc.fabric.api.networking.v1.ServerPlayConnectionEvents
import net.minecraft.commands.Commands
import org.slf4j.LoggerFactory

class RDIFabricClient : ClientModInitializer {
    override fun onInitializeClient() {
        val host = RDI.GAME_IP
        val nativeMagic = ZstdCompressionPipeline.verifyNativeLoaded()
        ClientRegionZstd.version()
        FabricRoomNetworking.register()
        FabricPacketExtensionsClient.register()
        DmFabricNetwork.register()
        GameIpc.start(FabricMcpGame, "fabric", DmIpc::hosting, DmIpc::query, DmIpc::health)
        registerDmLifecycle()
        FabricChunkCacheClient.register()
        SyncChunkIntegratedFabric.register()
        logger.info("RDI Fabric client initialized for {} (Zstd magic {})", host, nativeMagic)
    }

    private fun registerDmLifecycle() {
        CommandRegistrationCallback.EVENT.register { dispatcher, _, environment ->
            if (environment != Commands.CommandSelection.DEDICATED) DmLifecycle20.registerCommands(dispatcher)
        }
        ClientTickEvents.END_CLIENT_TICK.register { DmLifecycle20.onClientTick() }
        ClientPlayConnectionEvents.JOIN.register { listener, _, _ -> DmLifecycle20.onLoggingIn(listener.connection) }
        ClientPlayConnectionEvents.DISCONNECT.register { listener, _ -> DmLifecycle20.onLoggingOut(listener.connection) }
        ServerLifecycleEvents.SERVER_STARTING.register(DmLifecycle20::onServerStart)
        ServerTickEvents.END_SERVER_TICK.register(DmWorldCheckpointService::onServerTickPost)
        ServerPlayConnectionEvents.DISCONNECT.register { listener, _ -> DmWorldCheckpointService.onPlayerLoggedOut(listener.player) }
        ServerChunkEvents.CHUNK_UNLOAD.register { level, chunk -> DmWorldCheckpointService.onChunkUnload(level, chunk.pos) }
        ServerWorldEvents.UNLOAD.register { _, _ -> DmWorldCheckpointService.invalidateTerrain() }
        ServerLifecycleEvents.END_DATA_PACK_RELOAD.register { _, _, success ->
            if (success) DmWorldCheckpointService.invalidateTerrain()
        }
    }

    companion object {
        val logger = LoggerFactory.getLogger(RDIFabricClient::class.java)
    }
}
