package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.chunk.storage.EntityStorage;
import net.minecraft.world.level.chunk.storage.SimpleRegionStorage;
import net.minecraft.world.level.entity.ChunkEntities;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(EntityStorage.class)
public abstract class mDmEntities {
    @Shadow @Final private SimpleRegionStorage simpleRegionStorage;

    @WrapMethod(method = "storeEntities")
    private void rdi$save(ChunkEntities<Entity> entities, Operation<Void> original) {
        var info = simpleRegionStorage.storageInfo();
        try (var scope = DmStrictCaptureGuard.chunk(info.level(), info.dimension(), info.type(), entities.getPos())) {
            original.call(entities);
            if (scope != null) {
                if (entities.isEmpty()) scope.emptyEntities();
                scope.success();
            }
        }
    }

    @Inject(method = "name=/^lambda[$]storeEntities[$][0-9]+$/", require = 1, allow = 1, at = @At(value = "INVOKE", target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Object;Ljava/lang/Object;)V"))
    private static void rdi$error(CallbackInfo ci) {
        DmStrictCaptureGuard.error(true);
    }
}
