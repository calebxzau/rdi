package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import com.llamalad7.mixinextras.sugar.Local;
import java.io.File;
import java.util.concurrent.CompletableFuture;
import net.minecraft.core.HolderLookup;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.world.level.saveddata.SavedData;
import net.neoforged.neoforge.common.IOUtilities;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;

@Mixin(SavedData.class)
public abstract class mDmSavedData {

    @WrapMethod(method = "save(Ljava/io/File;Lnet/minecraft/core/HolderLookup$Provider;)V")
    private void rdi$save(File file, HolderLookup.Provider registries, Operation<Void> original) {
        try (var scope = !((SavedData) (Object) this).isDirty() ? null : DmStrictCaptureGuard.file(file.toPath())) {
            original.call(file, registries);
            if (scope != null) scope.success();
        }
    }

    @WrapOperation(method = "save(Ljava/io/File;Lnet/minecraft/core/HolderLookup$Provider;)V",
        at = @At(value = "INVOKE", target = "Lnet/neoforged/neoforge/common/IOUtilities;withIOWorker(Ljava/lang/Runnable;)V"))
    private void rdi$queue(Runnable task, Operation<Void> original, @Local(argsOnly = true) File file,
                           @Local(ordinal = 1) CompoundTag copied) {
        if (!DmStrictCaptureGuard.tracking()) {
            original.call(task);
            return;
        }
        calebxzau.rdi.mc.client.dm.DmTickCapture.freezeSavedData(file.toPath(), copied);
        CompletableFuture<Void> done = new CompletableFuture<>();
        original.call((Runnable) () -> {
            try {
                IOUtilities.writeNbtCompressed(copied, file.toPath());
                done.complete(null);
            } catch (java.io.IOException e) {
                done.completeExceptionally(e);
                org.slf4j.LoggerFactory.getLogger(SavedData.class).error("Could not save data {}", file, e);
            } catch (Throwable e) {
                done.completeExceptionally(e);
                throw e;
            }
        });
        DmStrictCaptureGuard.submitted(done);
    }
}
