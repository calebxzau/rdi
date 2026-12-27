package ipcprobe.mixin;

import ipcprobe.WorldProbe;
import net.minecraft.client.Minecraft;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(Minecraft.class)
public abstract class ClientProbe {
    @Inject(method = "tick", at = @At("RETURN"))
    private void probe$tick(CallbackInfo ci) throws java.io.IOException {
        WorldProbe.onTick();
    }
}
