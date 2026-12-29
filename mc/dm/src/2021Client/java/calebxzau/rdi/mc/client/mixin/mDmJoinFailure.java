package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmParticipantSession;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.screens.DisconnectedScreen;
import net.minecraft.client.gui.screens.Screen;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(Minecraft.class)
public abstract class mDmJoinFailure {
    @Inject(method = "setScreen", at = @At("HEAD"))
    private void rdi$joinFailed(Screen screen, CallbackInfo ci) {
        if (screen instanceof DisconnectedScreen failed) {
            DmParticipantSession.onJoinFailed((Minecraft) (Object) this, failed);
        }
    }
}
