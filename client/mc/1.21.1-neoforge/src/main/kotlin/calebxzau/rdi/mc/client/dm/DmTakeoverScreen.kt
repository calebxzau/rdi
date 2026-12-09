package calebxzau.rdi.mc.client.dm

import net.minecraft.client.gui.GuiGraphics
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.components.MultiLineLabel
import net.minecraft.client.gui.screens.Screen
import net.minecraft.network.chat.Component

/** Shown from the moment a guest loses its host, while it checks the host, waits for or performs a takeover. */
class DmTakeoverScreen(private val parent: Screen) : Screen(Component.literal(DmTakeoverService.title)) {
    private var button: Button? = null

    override fun init() {
        button = addRenderableWidget(Button.builder(label()) {
            DmTakeoverService.cancel()
            minecraft?.setScreen(parent)
        }.bounds(width / 2 - 100, height / 2 + 30, 200, 20).build())
    }

    override fun tick() {
        button?.message = label()
    }

    private fun label(): Component = Component.literal(if (DmTakeoverService.isFinished) "返回" else "取消")

    override fun shouldCloseOnEsc(): Boolean = false

    override fun render(guiGraphics: GuiGraphics, mouseX: Int, mouseY: Int, partialTick: Float) {
        // Screen.render draws the blurred background first; text drawn before it would be blurred too.
        super.render(guiGraphics, mouseX, mouseY, partialTick)
        guiGraphics.drawCenteredString(font, Component.literal(DmTakeoverService.title), width / 2, height / 2 - 40, 0xFFFFFF)
        // Wrapped: the longer messages do not fit on one line in a narrow window.
        MultiLineLabel.create(font, Component.literal(DmTakeoverService.status), width - 40)
            .renderCentered(guiGraphics, width / 2, height / 2 - 10, font.lineHeight, 0xAAAAAA)
    }
}
