package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.world.level.storage.LevelResource;
import net.minecraft.world.level.storage.LevelStorageSource.LevelStorageAccess;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(LevelStorageAccess.class)
public abstract class mDmLevel {

    @WrapMethod(method = "saveDataTag(Lnet/minecraft/core/RegistryAccess;Lnet/minecraft/world/level/storage/WorldData;Lnet/minecraft/nbt/CompoundTag;)V")
    private void rdi$save(net.minecraft.core.RegistryAccess access, net.minecraft.world.level.storage.WorldData data, CompoundTag player, Operation<Void> original) {
        try (var scope = DmStrictCaptureGuard.file(((LevelStorageAccess) (Object) this).getLevelPath(LevelResource.LEVEL_DATA_FILE))) {
            original.call(access, data, player);
            if (scope != null) scope.success();
        }
    }

    @Inject(method = "saveDataTag(Lnet/minecraft/core/RegistryAccess;Lnet/minecraft/world/level/storage/WorldData;Lnet/minecraft/nbt/CompoundTag;)V", at = @At(value = "INVOKE", target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Object;Ljava/lang/Object;)V"))
    private void rdi$error(CallbackInfo ci) {
        DmStrictCaptureGuard.error(false);
    }
}
