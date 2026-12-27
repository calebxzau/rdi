package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmLifecycle20;
import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import net.minecraft.server.MinecraftServer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(MinecraftServer.class)
public abstract class mDmServerLifecycle {
    @Inject(method = "runServer", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/server/MinecraftServer;onServerCrash(Lnet/minecraft/CrashReport;)V"))
    private void rdi$markCrash(CallbackInfo ci) {
        var session = DmStrictCaptureGuard.session((MinecraftServer) (Object) this);
        if (session != null) session.health.setStopFailed(true);
    }

    @Inject(method = "runServer", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/server/MinecraftServer;stopServer()V"))
    private void rdi$beforeStop(CallbackInfo ci) {
        DmLifecycle20.onServerStopping((MinecraftServer) (Object) this);
    }

    // Both successful and exceptional stop paths reach onServerExit, after the integrated override.
    @Inject(method = "runServer", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/server/MinecraftServer;onServerExit()V"))
    private void rdi$beforeExit(CallbackInfo ci) {
        DmLifecycle20.onServerStopped((MinecraftServer) (Object) this);
    }
}
