package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import net.minecraft.world.level.chunk.storage.ChunkSerializer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

@Mixin(ChunkSerializer.class)
public abstract class mDmForgeCaps {
    @Inject(method = "write", at = @At(value = "INVOKE",
        target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Throwable;)V"))
    private static void rdi$capabilityError(CallbackInfoReturnable<?> ci) {
        DmStrictCaptureGuard.error(true);
    }
}
