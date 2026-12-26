package calebxzhou.rdi.mc.client

import calebxzau.rdi.mc.zstdcodec.ZstdCompressionPipeline
import calebxzau.rdi.mc.ipc.GameIpc
import calebxzau.mc.common2021.mcp.GameSnapshots
import calebxzau.mc.common2021.RdiBatchChannel
import calebxzau.mc.common2021.RdiPacketRefChannel
import calebxzau.mc.common2021.RdiZstdStreamChannel
import calebxzau.rdi.mc.v20.client.RoomJoinUi20
// import calebxzhou.rdi.mc.client.chunkcache.RdiChunkCacheClient
// import calebxzhou.rdi.mc.client.chunkcache.RdiChunkCacheClientHandler
import calebxzhou.rdi.mc.client.network.RClientNetwork
import calebxzhou.rdi.mc.client.network.RClientBatching
import calebxzhou.rdi.mc.client.network.RClientIdle
import calebxzau.rdi.mc.v20.forge.idle.IdleChannel
import calebxzhou.rdi.mc.client.network.RClientPacketRefs
import calebxzhou.rdi.mc.client.network.RClientZstdStream
import calebxzau.rdi.mc.v20.client.GlobalPlayerListState
import calebxzhou.rdi.mc.client.mcpimpl.McpGameImpl
import calebxzhou.rdi.mc.client.mcpimpl.RecipeProcessIndex
import calebxzhou.rdi.mc.client.mcpimpl.McpNetwork
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.Button
import net.minecraftforge.api.distmarker.Dist
import net.minecraft.server.packs.resources.ResourceManagerReloadListener
import net.minecraftforge.client.event.ClientPlayerNetworkEvent
import net.minecraftforge.client.event.RegisterClientReloadListenersEvent
import net.minecraftforge.event.TagsUpdatedEvent
import net.minecraftforge.fml.javafmlmod.FMLJavaModLoadingContext
import net.minecraftforge.event.TickEvent
import net.minecraftforge.eventbus.api.SubscribeEvent
import net.minecraftforge.fml.common.Mod
import org.apache.logging.log4j.LogManager

/**
 * calebxzhou @ 2026-01-06 19:19
 */
@Mod("rdi")
@Mod.EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
class RDIMain {
    init {
        // Register region compression ID8 (zstd) before any world loads: saves downloaded from RDI hosts
        // use it, and an unknown ID makes the integrated server regenerate and overwrite those chunks.
        calebxzau.rdi.mc.client.chunkcache.ClientRegionZstd.version()
        RClientNetwork.register()
        RdiBatchChannel.register()
        RdiPacketRefChannel.register()
        RdiZstdStreamChannel.register()
        calebxzau.rdi.mc.v20.forge.l2.L2NameChannel.register()
        IdleChannel.register()
        calebxzau.rdi.mc.client.chunkcache.ChunkCacheClientNetwork.register()
        calebxzau.rdi.mc.client.syncchunk.SyncChunkForgeClient.register()
        calebxzau.rdi.mc.client.syncchunk.SyncChunkIntegratedForge.register()
        McpNetwork.register()
        FMLJavaModLoadingContext.get().modEventBus.addListener { event: RegisterClientReloadListenersEvent ->
            event.registerReloadListener(ResourceManagerReloadListener { GameSnapshots.invalidate() })
        }
        GameIpc.start(McpGameImpl, "forge")
        LogManager.getLogger("rdi").info("❄❄❄❄❄❄❄❄RDI客户端核心模块已加载❄❄❄❄❄❄❄❄")
    }

    companion object {
        init {
            ZstdCompressionPipeline.verifyNativeLoaded()
        }

        @JvmField
        var JOIN_BUTTON: Button = RoomJoinUi20.JOIN_BUTTON

        @JvmStatic
        fun layoutJoinButton(screenWidth: Int) {
            RoomJoinUi20.layoutJoinButton(screenWidth)
        }

        @SubscribeEvent
        @JvmStatic
        fun onClientJoinServer(event: ClientPlayerNetworkEvent.LoggingIn) {
            GameSnapshots.invalidate()
            GlobalPlayerListState.beginSession(event.connection)
            RClientBatching.onJoin(event.connection)
            RClientPacketRefs.onJoin(event.connection)
            RClientZstdStream.onJoin(event.connection)
            /* RdiChunkCacheClientHandler.clearDeferredPackets()
            RdiChunkCacheClient.open(
                Minecraft.getInstance().gameDirectory.toPath(),
                "${RDI.HOST_NAME}\n${RDI.GAME_IP}",
            )
            RdiChunkCacheClient.sendManifestAndReady() */
        }

        @SubscribeEvent
        @JvmStatic
        fun onClientTick(event: TickEvent.ClientTickEvent) {
            if (event.phase != TickEvent.Phase.END) return
            val minecraft = Minecraft.getInstance()
            val supported = minecraft.connection?.connection?.let(IdleChannel::isSupported) == true
            RClientIdle.onClientTick(minecraft, supported, IdleChannel::sendToServer)
        }

        @SubscribeEvent
        @JvmStatic
        fun onClientLeaveServer(event: ClientPlayerNetworkEvent.LoggingOut) {
            McpGameImpl.disconnect()
            RecipeProcessIndex.clear()
            GameSnapshots.invalidate()
            RClientIdle.reset()
            calebxzau.rdi.mc.client.l2.RClientL2Names.clear()
            GlobalPlayerListState.endSession(event.connection)
            RClientBatching.onLeave(event.connection)
            RClientPacketRefs.onLeave(event.connection)
            RClientZstdStream.onLeave(event.connection)
            /* RdiChunkCacheClientHandler.clearDeferredPackets()
            RdiChunkCacheClient.close() */
        }

        @SubscribeEvent
        @JvmStatic
        fun onTagsUpdated(event: TagsUpdatedEvent) {
            GameSnapshots.invalidate()
        }
    }
}
