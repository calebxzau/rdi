package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmLifecycle20;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.screens.Screen;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(Minecraft.class)
public abstract class mDmClientLifecycle {
    @Inject(method = "setScreen", at = @At("RETURN"))
    private void rdi$screenChanged(Screen screen, CallbackInfo ci) {
        DmLifecycle20.onScreenChanged(((Minecraft) (Object) this).screen);
    }

    @Inject(method = "clearLevel(Lnet/minecraft/client/gui/screens/Screen;)V", at = @At("HEAD"))
    private void rdi$beforeClearLevel(Screen screen, CallbackInfo ci) {
        DmLifecycle20.beforeClearLevel();
    }

    // Fabric can report a disconnect on the network thread. Minecraft still
    // drops all queued client tasks before closing the listener, which would
    // discard the deferred takeover check. Schedule it after that point.
    @Inject(method = "clearLevel(Lnet/minecraft/client/gui/screens/Screen;)V", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/client/multiplayer/ClientPacketListener;close()V"))
    private void rdi$closingConnection(Screen screen, CallbackInfo ci) {
        var listener = ((Minecraft) (Object) this).getConnection();
        if (listener != null) DmLifecycle20.onLoggingOut(listener.getConnection());
    }
}
