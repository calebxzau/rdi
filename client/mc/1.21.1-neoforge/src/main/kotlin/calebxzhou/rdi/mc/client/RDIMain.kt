package calebxzhou.rdi.mc.client

import calebxzau.rdi.mc.client.dm.DmAutoOpenService
import calebxzau.rdi.mc.client.dm.DmUi
import calebxzau.rdi.mc.zstdcodec.ZstdCompressionPipeline
import calebxzau.rdi.media.MediaLibrary
import calebxzhou.rdi.mc.client.mcp.standard.StandardMcpServer
import calebxzhou.rdi.mc.client.mcpimpl211.McpGameImpl
import calebxzhou.rdi.mc.client.mcpimpl211.Search
import calebxzhou.rdi.mc.client.rcmd.RcmdClientBridge211
import calebxzau.rdi.mc.client.preview.ItemPreviewExporter
import calebxzhou.rdi.mc.common.RDI
import calebxzhou.rdi.mc.rcmd.RcmdClientCommands
import com.google.common.net.HostAndPort
import net.minecraft.ChatFormatting
import net.minecraft.commands.Commands
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.screens.ConnectScreen
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.multiplayer.ServerData
import net.minecraft.client.multiplayer.resolver.ServerAddress
import net.minecraft.network.chat.ClickEvent
import net.minecraft.network.chat.Component
import net.minecraft.server.packs.resources.ResourceManagerReloadListener
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.fml.common.Mod
import net.neoforged.fml.event.lifecycle.FMLClientSetupEvent
import net.neoforged.neoforge.client.event.ClientChatEvent
import net.neoforged.neoforge.client.event.ClientPlayerNetworkEvent
import net.neoforged.neoforge.client.event.RegisterClientCommandsEvent
import net.neoforged.neoforge.client.event.RegisterClientReloadListenersEvent
import net.neoforged.neoforge.client.event.RenderFrameEvent
import org.slf4j.LoggerFactory
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.ThreadFactory

/**
 * calebxzhou @ 2026-01-10 22:33
 */
@Mod("rdi")
@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
class RDIMain {

    companion object {
        init {
            ZstdCompressionPipeline.verifyNativeLoaded()
        }

        val SCREENSHOT_EXECUTOR: ExecutorService =
            Executors.newSingleThreadExecutor(ThreadFactory { task: Runnable? ->
                val thread = Thread(task, "rdi-mcp-screenshot.md")
                thread.setDaemon(true)
                thread
            })
        @JvmStatic
        fun createHostButton(parent: Screen, screenWidth: Int): Button? {
            val target = DmAutoOpenService.launch
            if (target != null) {
                return Button.builder(Component.literal(target.label)) {
                    target.screen(parent)?.let(Minecraft.getInstance()::setScreen)
                }.bounds(screenWidth / 2 - 100, 0, 200, 20).build()
            }
            if (!DmUi.useLegacyHost()) return null
            return Button.builder(Component.literal("进入地图 · " + RDI.HOST_NAME)) {
                val hp = HostAndPort.fromString(RDI.GAME_IP)
                ConnectScreen.startConnecting(
                    TitleScreen(),
                    Minecraft.getInstance(),
                    ServerAddress(hp.getHost(), hp.getPort()),
                    ServerData("rdi", RDI.GAME_IP, ServerData.Type.OTHER),
                    false,
                    null
                )
            }.bounds(screenWidth / 2 - 100, 0, 200, 20).build()
        }
        @SubscribeEvent
        @JvmStatic
        fun onResourceReload(event: RegisterClientReloadListenersEvent) {
            event.registerReloadListener(ResourceManagerReloadListener {
                Search.refreshResourceIndex()
            })
        }
        @SubscribeEvent
        @JvmStatic
        fun onClientSetup(event: FMLClientSetupEvent) {
            // Running from startup lets the AI help on menus too; the shutdown hook stops it on exit.
            StandardMcpServer.start(McpGameImpl, null)
                .onSuccess { port -> LoggerFactory.getLogger(RDIMain::class.java).info("AI MCP URL: {}", StandardMcpServer.url(port)) }
                .onFailure { error -> LoggerFactory.getLogger(RDIMain::class.java).error("Failed to start the AI MCP server", error) }
            // Loading Opus the first time takes a while; keep it off the render thread and the first sound.
            Thread.ofPlatform().daemon().name("rdi-media-warmup").start {
                runCatching { MediaLibrary.load() }.onFailure { error ->
                    LoggerFactory.getLogger(RDIMain::class.java).error("Failed to load the Opus media runtime", error)
                }
            }
        }
        @SubscribeEvent
        @JvmStatic
        fun registerClientCommands(event: RegisterClientCommandsEvent) {
            val rdi = Commands.literal("rdi")
                .then(Commands.literal("mcp").executes { context ->
                    val port = StandardMcpServer.port
                    if (port == null) {
                        context.source.sendFailure(Component.literal("游戏MCP服务未启动"))
                        return@executes 0
                    }
                    val url = StandardMcpServer.url(port)
                    context.source.sendSuccess({
                        Component.literal("点击复制游戏MCP地址").withStyle(ChatFormatting.UNDERLINE)
                            .withStyle { it.withClickEvent(ClickEvent(ClickEvent.Action.COPY_TO_CLIPBOARD, url)) }
                    }, false)
                    1
                })
                .then(Commands.literal("preview")
                    .then(Commands.literal("export").executes { context ->
                        ItemPreviewExporter.forceExport()
                        context.source.sendSuccess({ Component.literal("预览图集导出已排队") }, false)
                        1
                    })
                )
            calebxzau.rdi.mc.client.dm.DmClientEvents.hostCommandBranch()?.let { rdi.then(it) }
            event.dispatcher.register(rdi)
        }

        @SubscribeEvent @JvmStatic
        fun onClientChat(event: ClientChatEvent) {
            val message = event.message
            if (!RcmdClientCommands.isRcmd(message)) {
                return
            }
            val minecraft = Minecraft.getInstance()
            val result = RcmdClientCommands.dispatch(RcmdClientBridge211(minecraft), message)
            if (!result.found) {
                return
            }
            event.setCanceled(true)
            RcmdClientCommands.reply(RcmdClientBridge211(minecraft), result.result)
        }

        @SubscribeEvent
        @JvmStatic
        fun onRenderFrame(event: RenderFrameEvent.Post) {
            ItemPreviewExporter.advance()
        }

        @SubscribeEvent
        @JvmStatic
        fun onClientJoinServer(event: ClientPlayerNetworkEvent.LoggingIn) {
            ItemPreviewExporter.onWorldEntered()

            Minecraft.getInstance().gui.apply {
                setTimes(10, 200, 20)
                setSubtitle(Component.literal("请务必阅读 公告置顶说明书"))
                setTitle(Component.empty())
            }
        }

        @SubscribeEvent
        @JvmStatic
        fun onClientLeaveServer(event: ClientPlayerNetworkEvent.LoggingOut) {
            ItemPreviewExporter.onWorldLeft()
        }
    }
}
