package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import net.minecraft.world.level.chunk.storage.EntityStorage;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(EntityStorage.class)
public abstract class mDmForgeEntities {
    // Forge catches and logs individual entity save failures inside this consumer.
    @Inject(method = "lambda$storeEntities$1(Lnet/minecraft/nbt/ListTag;Lnet/minecraft/world/entity/Entity;)V", at = @At(value = "INVOKE",
        target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Object;Ljava/lang/Object;)V"))
    private static void rdi$entityError(CallbackInfo ci) {
        DmStrictCaptureGuard.error(true);
    }
}
