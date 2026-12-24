package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.syncchunk.DmBuildCount
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkMutation
import calebxzau.rdi.mc.client.syncchunk.SyncChunkService
import calebxzau.rdi.mc.syncchunk.client.SyncChunkClientState
import net.minecraft.ChatFormatting
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.screens.ChatScreen
import net.minecraft.client.gui.screens.PauseScreen
import net.minecraft.network.Connection
import net.minecraft.network.chat.ClickEvent
import net.minecraft.network.chat.Component
import net.minecraft.network.chat.HoverEvent
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.client.event.ScreenEvent
import net.neoforged.neoforge.network.PacketDistributor

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
object DmSyncUi {
    const val creationNotice = "原存档会留在单人游戏列表里。房间里的改动不会影响原存档。"
    const val keepNotice = "换房主或重开房间后，远离所有玩家的未标记建筑可能会消失。"

    private fun action(label: String, command: String, color: ChatFormatting, hint: String) =
        Component.literal("[$label]").withStyle { style ->
            style.withColor(color)
                .withClickEvent(ClickEvent(ClickEvent.Action.RUN_COMMAND, command))
                .withHoverEvent(HoverEvent(HoverEvent.Action.SHOW_TEXT, Component.literal(hint)))
        }

    private fun mark() = action("标记脚下区域", "/rdi host chunk add", ChatFormatting.GREEN, "标记你现在站的这块地（16×16格）")
    private fun show() = action("查看已标记区域", "/syncchunk show", ChatFormatting.AQUA, "用绿框显示已标记区域，再点一次关闭")

    fun welcome() = Component.empty()
        .append(Component.literal("记得标记你的建筑！$keepNotice").withStyle(ChatFormatting.YELLOW))
        .append("\n").append(mark()).append(" ").append(show()).append(" ")
        .append(action("了解更多", "/rdi host chunk help", ChatFormatting.WHITE, "查看房间保存规则"))

    fun help() = Component.empty()
        .append(Component.literal("怎样保留建筑？\n").withStyle(ChatFormatting.GOLD))
        .append("换房主或重开房间时，除了已标记区域，只会保留每位玩家最后停留的区块和周围8个区块。\n")
        .append("要让基地、农场和铁路在大家走远后也能保留，请站到要保留的地方，点击标记。\n")
        .append("每次只标记脚下一个区块（16×16格）。大型建筑要分块标记。\n")
        .append(action("显示脚下区域边界", "/syncchunk here", ChatFormatting.YELLOW, "用黄框显示脚下区域，再点一次关闭"))
        .append(" ").append(mark()).append(" ").append(show())

    fun constructionHint(underfoot: Boolean) = Component.empty()
        .append(Component.literal(if (underfoot) "这里还没标记，换房主后建筑可能会消失。"
            else "你放置方块的地方还没标记。请先走到那里，再标记脚下区域。").withStyle(ChatFormatting.YELLOW))
        .append(mark())

    fun suggestionsPage(page: Int) = action("下一页", "/rdi host chunk suggest $page", ChatFormatting.AQUA, "查看更多未标记区域")

    fun confirmation(mutation: DmSyncChunkMutation, underfoot: Boolean): Component {
        val area = if (underfoot) "脚下区域" else "刚才所在的区域"
        val text = when (mutation.outcome) {
            DmSyncChunkMutation.Outcome.Added -> "已标记${area}，换房主后也会保留。"
            DmSyncChunkMutation.Outcome.AlreadyPresent -> "${area}已经标记过了。"
            DmSyncChunkMutation.Outcome.Removed -> "已取消${area}的标记。"
            DmSyncChunkMutation.Outcome.AlreadyAbsent -> "${area}没有标记。"
        }
        val snapshot = mutation.snapshot
        return Component.literal("${text}已标记${snapshot.chunks.size}/${snapshot.limits.maxTotal}个区域。")
            .withStyle(ChatFormatting.GREEN)
    }

    internal fun chunkLabel(count: Int?, marked: Boolean?): String = when (count) {
        null -> "标记列表未加载"
        0 -> "还没有标记区域，请记得标记重要建筑"
        else -> "已标记${count}个区域 · " + when (marked) {
            true -> "脚下区域已标记"
            false -> "脚下区域未标记"
            null -> "脚下区域状态未知"
        }
    }

    internal fun confirmationLabel(seconds: Long?): String =
        seconds?.let { "上次确认在${it}秒前" } ?: "本次连接尚未确认"

    private class BuildReminder(screen: PauseScreen) : Button(
        screen.width / 2 - 120, 4, 240, 16, Component.empty(), {
            val minecraft = Minecraft.getInstance()
            minecraft.setScreen(ChatScreen(""))
            minecraft.connection?.sendUnsignedCommand("rdi host chunk suggest")
        }, DEFAULT_NARRATION
    ) {
        init { visible = false }
    }

    @JvmStatic
    @SubscribeEvent
    fun onPauseMenu(event: ScreenEvent.Init.Post) {
        val screen = event.screen as? PauseScreen ?: return
        if (!screen.showsPauseMenu()) return
        val minecraft = Minecraft.getInstance()
        val listener = minecraft.connection ?: return
        val server = minecraft.singleplayerServer
        if (server != null) {
            if (DmHostService.hostedRoom(server) == null) return
            val id = minecraft.player?.uuid ?: return
            event.addListener(BuildReminder(screen))
            server.execute {
                val player = server.playerList.getPlayer(id) ?: return@execute
                val count = SyncChunkService.suggestionCount(player) ?: return@execute
                minecraft.execute { showBuildCount(listener.connection, count) }
            }
        } else if (minecraft.currentServer is DmServerData && listener.hasChannel(DmBuildCount.TYPE)) {
            event.addListener(BuildReminder(screen))
            PacketDistributor.sendToServer(DmBuildCount(0))
        }
    }

    internal fun showBuildCount(connection: Connection, count: Int) {
        val minecraft = Minecraft.getInstance()
        if (minecraft.connection?.connection !== connection) return
        val screen = minecraft.screen as? PauseScreen ?: return
        val button = screen.children().filterIsInstance<BuildReminder>().firstOrNull() ?: return
        button.visible = count > 0
        button.message = Component.literal("${count}个建筑区域可能需要标记 · 查看详情").withStyle(ChatFormatting.YELLOW)
    }

    @JvmStatic
    @SubscribeEvent
    fun renderPauseMenu(event: ScreenEvent.Render.Post) {
        val screen = event.screen as? PauseScreen ?: return
        if (!screen.showsPauseMenu()) return
        val minecraft = Minecraft.getInstance()
        val server = minecraft.getSingleplayerServer() ?: return
        if (DmHostService.hostedRoom(server) == null) return
        val snapshot = DmHostService.joinSession(server)?.let {
            DmWorldCheckpointService.snapshot(it.hostId, it.sessionId)
        }
        val font = minecraft.font
        val graphics = event.guiGraphics
        val bottom = screen.children().filterIsInstance<Button>().maxOfOrNull { it.y + it.height } ?: return
        val lineHeight = font.lineHeight + 2
        // A short window can leave less than two lines beneath the disconnect button.
        val y = if (bottom + 6 + 2 * lineHeight <= screen.height) bottom + 6 else 8
        val count = snapshot?.syncChunkCount
        val color = when (count) {
            0 -> 0xFF6666
            null -> 0xFFCC66
            else -> 0xFFFFFF
        }
        val state = snapshot?.status ?: "等待房主连接"
        val confirmation = confirmationLabel(snapshot?.secondsSinceConfirmation)
        val maxWidth = screen.width - 12
        val statusColor = if (snapshot?.lastError != null) 0xFFAA66 else 0xFFFFFF
        val chunks = chunkLabel(count, currentChunkMarked(minecraft))
        val suffix = " · $confirmation"
        val stateWidth = maxWidth - font.width(suffix)
        val line = if (stateWidth > 0) font.plainSubstrByWidth(state, stateWidth) + suffix else confirmation
        if (y == 8 && screen.children().any { it is BuildReminder && it.visible }) {
            graphics.drawCenteredString(font, line, screen.width / 2, 24, statusColor)
        } else {
            graphics.drawCenteredString(font, font.plainSubstrByWidth(chunks, maxWidth), screen.width / 2, y, color)
            graphics.drawCenteredString(font, line, screen.width / 2, y + lineHeight, statusColor)
        }
    }

    private fun currentChunkMarked(minecraft: Minecraft): Boolean? {
        val player = minecraft.player ?: return null
        val pos = player.chunkPosition()
        val chunks = SyncChunkClientState.chunksIn(player.connection.connection, player.level().dimension().location().toString())
        return chunks?.any { it.chunkX == pos.x && it.chunkZ == pos.z }
    }
}
