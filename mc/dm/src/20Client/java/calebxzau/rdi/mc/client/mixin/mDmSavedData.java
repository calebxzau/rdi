package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import calebxzau.rdi.mc.client.dm.DmTickCapture;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.world.level.saveddata.SavedData;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;

import java.io.File;
import java.io.IOException;

@Mixin(SavedData.class)
public abstract class mDmSavedData {
    @WrapMethod(method = "save(Ljava/io/File;)V")
    private void rdi$save(File file, Operation<Void> original) {
        try (var scope = ((SavedData) (Object) this).isDirty() ? DmStrictCaptureGuard.file(file.toPath()) : null) {
            original.call(file);
            if (scope != null) scope.success();
        }
    }

    // 1.20.1 catches IOException and clears the dirty flag even after a failed write.
    @WrapOperation(method = "save(Ljava/io/File;)V", at = @At(value = "INVOKE",
        target = "Lnet/minecraft/nbt/NbtIo;writeCompressed(Lnet/minecraft/nbt/CompoundTag;Ljava/io/File;)V"))
    private void rdi$write(CompoundTag tag, File file, Operation<Void> original) throws IOException {
        if (DmStrictCaptureGuard.tracking()) DmTickCapture.freezeSavedData(file.toPath(), tag);
        boolean saved = false;
        try {
            original.call(tag, file);
            saved = true;
        } finally {
            if (!saved) DmStrictCaptureGuard.error(false);
        }
    }
}
