package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import net.minecraft.server.MinecraftServer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(MinecraftServer.class)
public abstract class mDmServer {

    // IntegratedServer can still throw after super.stopServer(). Acknowledge only
    // a normal virtual return, independently of loader-specific stop callbacks.
    @Inject(method = "runServer", at = @At(value = "INVOKE",
        target = "Lnet/minecraft/server/MinecraftServer;stopServer()V", shift = At.Shift.AFTER))
    private void rdi$stopped(CallbackInfo ci) {
        var session = DmStrictCaptureGuard.session((MinecraftServer) (Object) this);
        if (session != null) session.health.setStoppedCleanly(true);
    }

    // Vanilla catches both level close and world lock release failures.
    @Inject(method = "stopServer", require = 2, at = {
        @At(value = "INVOKE", target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Throwable;)V"),
        @At(value = "INVOKE", target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Object;Ljava/lang/Object;)V")
    })
    private void rdi$closeFailure(CallbackInfo ci) {
        var session = DmStrictCaptureGuard.session((MinecraftServer) (Object) this);
        if (session != null) session.health.setStopFailed(true);
    }
}
