package calebxzau.rdi.mc.client.dm

import net.minecraft.client.gui.screens.PauseScreen
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.client.event.ScreenEvent

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
object DmSyncUiNeoForge {
    @JvmStatic
    @SubscribeEvent
    fun onPauseMenu(event: ScreenEvent.Init.Post) {
        val screen = event.screen as? PauseScreen ?: return
        if (screen.showsPauseMenu()) DmSyncUi.onPauseMenu(screen, event::addListener)
    }

    @JvmStatic
    @SubscribeEvent
    fun renderPauseMenu(event: ScreenEvent.Render.Post) {
        val screen = event.screen as? PauseScreen ?: return
        if (screen.showsPauseMenu()) DmSyncUi.renderPauseMenu(screen, event.guiGraphics)
    }
}
