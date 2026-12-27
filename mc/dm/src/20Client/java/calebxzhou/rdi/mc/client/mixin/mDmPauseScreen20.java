package calebxzhou.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmSyncUi;
import net.minecraft.client.gui.GuiGraphics;
import net.minecraft.client.gui.screens.PauseScreen;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.network.chat.Component;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(PauseScreen.class)
public abstract class mDmPauseScreen20 extends Screen {
    @Shadow @Final private boolean showPauseMenu;

    protected mDmPauseScreen20(Component title) {
        super(title);
    }

    @Inject(method = "init", at = @At("TAIL"))
    private void rdi$addBuildReminder(CallbackInfo ci) {
        if (showPauseMenu) {
            DmSyncUi.INSTANCE.onPauseMenu((PauseScreen) (Object) this, widget -> {
                addRenderableWidget(widget);
                return kotlin.Unit.INSTANCE;
            });
        }
    }

    @Inject(method = "render", at = @At("TAIL"))
    private void rdi$drawSyncStatus(GuiGraphics graphics, int x, int y, float partialTick, CallbackInfo ci) {
        if (showPauseMenu) DmSyncUi.INSTANCE.renderPauseMenu((PauseScreen) (Object) this, graphics);
    }
}
