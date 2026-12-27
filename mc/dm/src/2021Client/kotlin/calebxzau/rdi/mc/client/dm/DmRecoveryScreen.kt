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
) : DmScreen(Component.literal(when (choice) {
    Choice.CompleteUpload -> "本地存档尚未同步到云端"
    Choice.DamagedWorld -> "上次游戏可能没有正常保存"
    Choice.PreserveLocal -> "无法验证本地存档"
})) {
    private val message = Component.literal(when (choice) {
        Choice.CompleteUpload -> "上次退出时，游戏进度已完整保存在本地。建议恢复本地存档并上传到云端。"
        Choice.DamagedWorld -> "使用云端存档可以从上次成功同步的进度继续。\n恢复本地存档可能找回未同步的进度，也可能出现物品异常或部分回档。"
        Choice.PreserveLocal -> "本地存档无法验证，已保留原始文件。使用房主存档或取消接管？"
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
                button("恢复本地存档并上传（推荐）", Decision.RestoreUpload)
                button("使用云端存档", Decision.UseHost)
            }
            Choice.DamagedWorld -> {
                button("使用云端存档（推荐）", Decision.UseHost)
                button("尝试恢复本地存档", Decision.RescueLocal)
            }
            Choice.PreserveLocal -> button("使用房主存档", Decision.UseHost)
        }
        button("取消进入", Decision.Cancel)
    }

    override fun onClose() = decide(Decision.Cancel)

    override fun removed() = decide(Decision.Cancel)

    override fun render(guiGraphics: GuiGraphics, mouseX: Int, mouseY: Int, partialTick: Float) {
        super.render(guiGraphics, mouseX, mouseY, partialTick)
        guiGraphics.drawCenteredString(font, title, width / 2, top, 0xFFFFFF)
        lines.renderCentered(guiGraphics, width / 2, top + 20, font.lineHeight, 0xAAAAAA)
        guiGraphics.drawCenteredString(font, "请在2分钟内选择。超时将取消进入，保留两份存档。", width / 2,
            top + lines.lineCount * font.lineHeight + 108, 0xAAAAAA)
    }
}
