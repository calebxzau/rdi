package ipcprobe.mixin;

import ipcprobe.WorldProbe;
import net.minecraft.server.MinecraftServer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(MinecraftServer.class)
public abstract class ServerProbe {
    @Inject(method = "tickServer", at = @At("RETURN"))
    private void probe$tick(CallbackInfo ci) {
        WorldProbe.onServer((MinecraftServer) (Object) this);
    }

    @Inject(method = "stopServer", at = @At("HEAD"))
    private void probe$stopping(CallbackInfo ci) throws InterruptedException {
        WorldProbe.delayLocalSave((MinecraftServer) (Object) this);
    }

    @Inject(method = "stopServer", at = @At("RETURN"))
    private void probe$stopped(CallbackInfo ci) {
        WorldProbe.onStopped((MinecraftServer) (Object) this);
    }
}
