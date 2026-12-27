package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import java.util.concurrent.CompletableFuture;
import net.minecraft.world.level.chunk.storage.IOWorker;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

@Mixin(IOWorker.class)
public abstract class mDmWorker {

    @Inject(method = "store", at = @At("HEAD"))
    private void rdi$start(CallbackInfoReturnable<CompletableFuture<Void>> ci) {
        DmStrictCaptureGuard.startingChunkWrite();
    }

    @Inject(method = "store", at = @At("RETURN"))
    private void rdi$store(CallbackInfoReturnable<CompletableFuture<Void>> ci) {
        DmStrictCaptureGuard.submitted(ci.getReturnValue());
    }
}
