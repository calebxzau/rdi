package ipcprobe.mixin;

import calebxzau.rdi.mc.client.dm.DmLauncherCapture;
import ipcprobe.ChunkProbe;
import java.util.UUID;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/** Enter after Rust has accepted the capture, before the game sends the first batch. */
@Mixin(value = DmLauncherCapture.class, remap = false)
public abstract class CaptureMarker {
    @Shadow @Final private UUID gateway;
    @Shadow @Final private Long finalDeadline;

    @Inject(method = "capture", at = @At("HEAD"), require = 1, allow = 1)
    private void probe$duringCapture(CallbackInfoReturnable<?> reply) throws InterruptedException {
        if (gateway != null && finalDeadline == null) ChunkProbe.duringCapture(gateway);
    }
}
