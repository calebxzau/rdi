package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import net.minecraft.world.level.storage.PrimaryLevelData;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.ModifyArg;

@Mixin(PrimaryLevelData.class)
public abstract class mDmWorldData {

    @ModifyArg(method = "setTagData", at = @At(value = "INVOKE",
        target = "Lcom/mojang/serialization/DataResult;resultOrPartial(Ljava/util/function/Consumer;)Ljava/util/Optional;"), index = 0)
    private java.util.function.Consumer<String> rdi$codec(java.util.function.Consumer<String> log) {
        return message -> {
            DmStrictCaptureGuard.error(true);
            log.accept(message);
        };
    }

    @ModifyArg(method = "setTagData", at = @At(value = "INVOKE",
        target = "Lcom/mojang/serialization/DataResult;ifError(Ljava/util/function/Consumer;)Lcom/mojang/serialization/DataResult;"), index = 0)
    private java.util.function.Consumer<Object> rdi$config(java.util.function.Consumer<Object> log) {
        return error -> {
            DmStrictCaptureGuard.error(true);
            log.accept(error);
        };
    }
}
