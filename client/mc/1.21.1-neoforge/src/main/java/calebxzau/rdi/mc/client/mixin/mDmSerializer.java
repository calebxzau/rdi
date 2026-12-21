package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import calebxzau.rdi.mc.client.dm.DmTerrainCache;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import com.llamalad7.mixinextras.sugar.Local;
import com.mojang.serialization.Codec;
import com.mojang.serialization.DataResult;
import com.mojang.serialization.DynamicOps;
import net.minecraft.core.Holder;
import net.minecraft.core.Registry;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.PalettedContainerRO;
import net.minecraft.world.level.chunk.storage.ChunkSerializer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.ModifyArg;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

@Mixin(ChunkSerializer.class)
public abstract class mDmSerializer {

    @WrapOperation(method = "write", require = 0, at = @At(value = "INVOKE",
        target = "Lnet/minecraft/world/level/chunk/storage/ChunkSerializer;makeBiomeCodec(Lnet/minecraft/core/Registry;)Lcom/mojang/serialization/Codec;"))
    private static Codec<PalettedContainerRO<Holder<Biome>>> rdi$biomeCodec(
        Registry<Biome> registry, Operation<Codec<PalettedContainerRO<Holder<Biome>>>> original,
        @Local(argsOnly = true) ChunkAccess chunk
    ) {
        var cached = DmTerrainCache.biomeCodec(chunk, registry);
        return cached != null ? cached : original.call(registry);
    }

    @WrapOperation(method = "write", require = 0, at = @At(value = "INVOKE",
        target = "Lcom/mojang/serialization/Codec;encodeStart(Lcom/mojang/serialization/DynamicOps;Ljava/lang/Object;)Lcom/mojang/serialization/DataResult;"))
    private static DataResult<?> rdi$encodePalette(
        Codec<?> codec, DynamicOps<?> ops, Object value, Operation<DataResult<?>> original,
        @Local(argsOnly = true) ChunkAccess chunk
    ) {
        CompoundTag tag = DmTerrainCache.lookup(chunk, codec, ops, value);
        return tag != null ? DataResult.success(tag) : original.call(codec, ops, value);
    }

    @Inject(method = "write", at = @At(value = "INVOKE", target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Throwable;)V"))
    private static void rdi$error(CallbackInfoReturnable<?> ci) {
        DmStrictCaptureGuard.error(true);
    }

    @ModifyArg(method = "write", at = @At(value = "INVOKE",
        target = "Lcom/mojang/serialization/DataResult;resultOrPartial(Ljava/util/function/Consumer;)Ljava/util/Optional;"), index = 0)
    private static java.util.function.Consumer<String> rdi$codec(java.util.function.Consumer<String> log) {
        return message -> {
            DmStrictCaptureGuard.error(true);
            log.accept(message);
        };
    }
}
