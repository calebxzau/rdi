package ipcprobe.mixin;

import calebxzau.rdi.mc.client.syncchunk.LauncherSyncChunkTransport;
import ipcprobe.ChunkProbe;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/** Hold the successful IPC response on its worker until the replacement binding removes the marker. */
@Mixin(value = LauncherSyncChunkTransport.class, remap = false)
public abstract class DelayedMarker {
    // Kotlin Result mangles the method name with a dash, which needs a regex selector.
    @Inject(method = "name=/^add-[A-Za-z0-9_-]+$/", at = @At("RETURN"), require = 1, allow = 1)
    private void probe$oldReply(CallbackInfoReturnable<?> reply) throws InterruptedException {
        ChunkProbe.delayOldReply();
    }
}
