package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import net.minecraft.world.level.chunk.storage.ChunkSerializer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.ModifyArg;

@Mixin(ChunkSerializer.class)
public abstract class mDmSerializer {
    @ModifyArg(method = "write", at = @At(value = "INVOKE",
        target = "Lcom/mojang/serialization/DataResult;resultOrPartial(Ljava/util/function/Consumer;)Ljava/util/Optional;"), index = 0)
    private static java.util.function.Consumer<String> rdi$codec(java.util.function.Consumer<String> log) {
        return message -> {
            DmStrictCaptureGuard.error(true);
            log.accept(message);
        };
    }
}
