package calebxzau.rdi.mc.client.dm

import net.minecraft.client.gui.GuiGraphics
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.components.MultiLineLabel
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.Minecraft
import net.minecraft.network.chat.Component
import java.util.UUID

class DmHostCreationScreen : Screen(Component.literal("创建房间")) {
    private lateinit var cancelButton: Button
    private lateinit var returnButton: Button
    private lateinit var copyButton: Button
    private lateinit var retryButton: Button

    override fun isPauseScreen(): Boolean = statePauseWorld

    override fun shouldCloseOnEsc(): Boolean = false

    override fun onClose() {
        if (stateCanCancel) DmHostCreationService.cancel()
    }

    override fun init() {
        cancelButton = addRenderableWidget(Button.builder(Component.literal("取消")) { DmHostCreationService.cancel() }
            .bounds(width / 2 - 105, height / 2 + 30, 100, 20).build())
        returnButton = addRenderableWidget(Button.builder(Component.literal("返回原世界")) { DmHostCreationService.returnToWorld() }
            .bounds(width / 2 + 5, height / 2 + 30, 100, 20).build())
        copyButton = addRenderableWidget(Button.builder(Component.literal("复制房间ID")) {
            stateHostId?.let { id -> Minecraft.getInstance().keyboardHandler.clipboard = id.toString() }
        }.bounds(width / 2 - 105, height / 2 + 55, 210, 20).build())
        retryButton = addRenderableWidget(Button.builder(Component.literal("重试原建房请求")) { DmHostCreationService.retry() }
            .bounds(width / 2 - 105, height / 2 + 55, 210, 20).build())
        refreshButtons()
    }

    private fun refreshButtons() {
        cancelButton.active = stateCanCancel
        returnButton.active = !statePauseWorld
        retryButton.visible = DmHostCreationService.canRetry()
        retryButton.active = retryButton.visible
        copyButton.visible = stateHostId != null && !retryButton.visible
        copyButton.active = copyButton.visible
    }

    override fun render(guiGraphics: GuiGraphics, mouseX: Int, mouseY: Int, partialTick: Float) {
        refreshButtons()
        // Screen.render draws the blurred background first; text drawn before it would be blurred too.
        super.render(guiGraphics, mouseX, mouseY, partialTick)
        // Wrapped for narrow windows; a message of more than two lines grows upwards, away from the progress bar.
        val label = MultiLineLabel.create(font, stateMessage, width - 40)
        val top = minOf(height / 2 - 30, height / 2 - 12 - label.lineCount * font.lineHeight)
        guiGraphics.drawCenteredString(font, title, width / 2, minOf(height / 2 - 55, top - 16), 0xFFFFFF)
        label.renderCentered(guiGraphics, width / 2, top, font.lineHeight, 0xFFFFFF)
        val barWidth = 220
        guiGraphics.fill(width / 2 - barWidth / 2, height / 2 - 5, width / 2 + barWidth / 2, height / 2 + 3, 0xFF444444.toInt())
        guiGraphics.fill(width / 2 - barWidth / 2, height / 2 - 5, width / 2 - barWidth / 2 + (barWidth * stateProgress.coerceIn(0f, 1f)).toInt(), height / 2 + 3, 0xFF55AA55.toInt())
        MultiLineLabel.create(font, Component.literal(DmSyncUi.creationNotice), width - 24)
            .renderCentered(guiGraphics, width / 2, height / 2 + 86, font.lineHeight, 0xFFCC66)
    }

    companion object {
        private var stateMessage = Component.literal("正在准备")
        private var stateProgress = 0f
        private var stateCanCancel = true
        private var stateHostId: UUID? = null
        private var statePauseWorld = true

        fun update(message: String, progress: Float, canCancel: Boolean, hostId: UUID?, pauseWorld: Boolean = true) {
            stateMessage = Component.literal(message)
            stateProgress = progress
            stateCanCancel = canCancel
            stateHostId = hostId
            statePauseWorld = pauseWorld
        }
    }
}
