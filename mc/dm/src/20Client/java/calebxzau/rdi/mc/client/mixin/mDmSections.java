package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.storage.SectionStorage;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.entity.ai.village.poi.PoiManager;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.ModifyArg;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(SectionStorage.class)
public abstract class mDmSections {
    @Shadow @Final protected LevelHeightAccessor levelHeightAccessor;

    @WrapMethod(method = "writeColumn(Lnet/minecraft/world/level/ChunkPos;)V")
    private void rdi$save(ChunkPos pos, Operation<Void> original) {
        if (!((Object) this instanceof PoiManager) || !(levelHeightAccessor instanceof ServerLevel level)) {
            original.call(pos);
            return;
        }
        try (var scope = DmStrictCaptureGuard.chunk(level, "poi", pos)) {
            original.call(pos);
            if (scope != null) scope.success();
        }
    }

    @ModifyArg(method = "writeColumn(Lnet/minecraft/world/level/ChunkPos;Lcom/mojang/serialization/DynamicOps;)Lcom/mojang/serialization/Dynamic;", at = @At(value = "INVOKE",
        target = "Lcom/mojang/serialization/DataResult;resultOrPartial(Ljava/util/function/Consumer;)Ljava/util/Optional;"), index = 0)
    private java.util.function.Consumer<String> rdi$codec(java.util.function.Consumer<String> log) {
        return message -> {
            DmStrictCaptureGuard.error(true);
            log.accept(message);
        };
    }

    @Inject(method = "writeColumn(Lnet/minecraft/world/level/ChunkPos;)V", at = @At(value = "INVOKE", target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Object;)V"))
    private void rdi$error(CallbackInfo ci) {
        DmStrictCaptureGuard.error(true);
    }
}
