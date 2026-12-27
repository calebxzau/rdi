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
        if (!DmStrictCaptureGuard.tracking()) return log;
        return message -> {
            DmStrictCaptureGuard.error(true);
            log.accept(message);
        };
    }

    @ModifyArg(method = "setTagData", at = @At(value = "INVOKE",
        target = "Lcom/mojang/datafixers/util/Either;ifRight(Ljava/util/function/Consumer;)Lcom/mojang/datafixers/util/Either;"), index = 0)
    private java.util.function.Consumer<Object> rdi$configuration(java.util.function.Consumer<Object> log) {
        if (!DmStrictCaptureGuard.tracking()) return log;
        return message -> {
            DmStrictCaptureGuard.error(true);
            log.accept(message);
        };
    }
}
