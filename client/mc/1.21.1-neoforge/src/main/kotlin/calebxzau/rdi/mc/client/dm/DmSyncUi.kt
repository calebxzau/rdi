package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.syncchunk.client.SyncChunkClientState
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.screens.PauseScreen
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.client.event.ScreenEvent

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
object DmSyncUi {
    const val keepNotice = "原单人存档保留在单人列表。换房主或重开后仅保留标记的同步区块和每位玩家最后位置周围3×3区块。"
    const val emptyNotice = "警告！同步区块为0个，换房主或重开后仅保留每位玩家最后位置周围3×3区块。请在重要建筑和铁路所在区块输入/rdi host chunk add。"

    internal fun chunkLabel(count: Int?, marked: Boolean?): String = when (count) {
        null -> "同步区块未加载"
        0 -> "警告！同步区块为0个，请用/rdi host chunk add标记"
        else -> "已确认同步区块${count}个 · " + when (marked) {
            true -> "脚下区块已标记"
            false -> "脚下区块未标记"
            null -> "脚下区块状态未知"
        }
    }

    internal fun confirmationLabel(seconds: Long?): String =
        seconds?.let { "上次确认在${it}秒前" } ?: "本次连接尚未确认"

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
        graphics.drawCenteredString(font, font.plainSubstrByWidth(chunks, maxWidth), screen.width / 2, y, color)
        graphics.drawCenteredString(font, line, screen.width / 2, y + lineHeight, statusColor)
    }

    private fun currentChunkMarked(minecraft: Minecraft): Boolean? {
        val player = minecraft.player ?: return null
        val pos = player.chunkPosition()
        val chunks = SyncChunkClientState.chunksIn(player.connection.connection, player.level().dimension().location().toString())
        return chunks?.any { it.chunkX == pos.x && it.chunkZ == pos.z }
    }
}
