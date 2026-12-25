package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.DmWorldSession.Choice
import calebxzau.rdi.mc.client.dm.DmWorldSession.Decision
import net.minecraft.client.gui.GuiGraphics
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.components.MultiLineLabel
import net.minecraft.client.gui.screens.Screen
import net.minecraft.network.chat.Component

internal class DmRecoveryScreen(
    private val choice: Choice,
    private val decide: (Decision) -> Unit,
) : Screen(Component.literal("发现上次未同步的存档")) {
    private val message = Component.literal(when (choice) {
        Choice.CompleteUpload -> "上次退出时已完整保存，可以恢复并上传进度。"
        Choice.DamagedWorld -> "上次保存可能不完整。抢救本机副本可能导致物品异常或部分回档。"
    })
    private var lines = MultiLineLabel.EMPTY
    private var top = 0

    override fun init() {
        val buttonWidth = minOf(200, width - 20)
        lines = MultiLineLabel.create(font, message, width - 30)
        top = (height - lines.lineCount * font.lineHeight - 100) / 2
        var y = top + lines.lineCount * font.lineHeight + 32
        fun button(label: String, decision: Decision) {
            addRenderableWidget(Button.builder(Component.literal(label)) { decide(decision) }
                .bounds((width - buttonWidth) / 2, y, buttonWidth, 20).build())
            y += 24
        }
        when (choice) {
            Choice.CompleteUpload -> {
                button("恢复并上传（推荐）", Decision.RestoreUpload)
                button("使用房间存档", Decision.UseHost)
            }
            Choice.DamagedWorld -> {
                button("使用房间存档（推荐）", Decision.UseHost)
                button("尝试抢救本机副本", Decision.RescueLocal)
            }
        }
        button("取消进入", Decision.Cancel)
    }

    override fun onClose() = decide(Decision.Cancel)

    override fun removed() = decide(Decision.Cancel)

    override fun render(guiGraphics: GuiGraphics, mouseX: Int, mouseY: Int, partialTick: Float) {
        super.render(guiGraphics, mouseX, mouseY, partialTick)
        guiGraphics.drawCenteredString(font, title, width / 2, top, 0xFFFFFF)
        lines.renderCentered(guiGraphics, width / 2, top + 20, font.lineHeight, 0xAAAAAA)
        guiGraphics.drawCenteredString(font, "请在2分钟内选择，超时会保留存档并停止进入。", width / 2,
            top + lines.lineCount * font.lineHeight + 108, 0xAAAAAA)
    }
}
