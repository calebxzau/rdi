package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import calebxzau.rdi.mc.syncchunk.SyncChunkKey;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import java.util.function.Consumer;
import java.util.function.Predicate;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ImposterProtoChunk;
import net.minecraft.world.level.chunk.LevelChunk;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.ModifyArg;

@Mixin(ChunkMap.class)
public abstract class mDmChunkMap {
    @Shadow @Final private ServerLevel level;

    @WrapMethod(method = "save")
    private boolean rdi$save(ChunkAccess chunk, Operation<Boolean> original) {
        var session = DmStrictCaptureGuard.session(level.getServer());
        if (session == null || !chunk.isUnsaved()) return original.call(chunk);
        try (var scope = DmStrictCaptureGuard.chunk(level, "region", chunk.getPos())) {
            boolean saved = original.call(chunk);
            if (scope != null && (saved || !(chunk instanceof LevelChunk || chunk instanceof ImposterProtoChunk))) scope.success();
            return saved;
        }
    }

    @Unique
    private boolean rdi$force(ChunkAccess chunk, boolean finalOnly) {
        var session = DmStrictCaptureGuard.session(level.getServer());
        if (session == null || (finalOnly && !session.health.getStopping())) return false;
        if (chunk instanceof ImposterProtoChunk wrapped) chunk = wrapped.getWrapped();
        if (!(chunk instanceof LevelChunk)) return false;
        var pos = chunk.getPos();
        if (!session.keep.contains(new SyncChunkKey(level.dimension().location().toString(), pos.x, pos.z))) return false;
        chunk.setUnsaved(true);
        return true;
    }

    // The synthetic lambda name differs after Forge and Fabric remapping.
    @ModifyArg(method = "scheduleUnload", at = @At(value = "INVOKE",
        target = "Ljava/util/concurrent/CompletableFuture;thenAcceptAsync(Ljava/util/function/Consumer;Ljava/util/concurrent/Executor;)Ljava/util/concurrent/CompletableFuture;"), index = 0)
    private Consumer<ChunkAccess> rdi$unload(Consumer<ChunkAccess> unload) {
        return chunk -> {
            try {
                rdi$force(chunk, false);
                unload.accept(chunk);
            } catch (RuntimeException | Error failure) {
                // The holder may already be gone from pendingUnloads before a
                // loader callback aborts the save. Do not reuse stale disk data.
                if (chunk != null) {
                    try (var ignored = DmStrictCaptureGuard.chunk(level, "region", chunk.getPos())) {
                        // Closing without success records a failed generation.
                    }
                }
                throw failure;
            }
        };
    }

    // Only the list construction, never the do/while save predicate.
    @ModifyArg(method = "saveAllChunks", at = @At(value = "INVOKE",
        target = "Ljava/util/stream/Stream;filter(Ljava/util/function/Predicate;)Ljava/util/stream/Stream;", ordinal = 0), index = 0)
    private Predicate<ChunkHolder> rdi$flush(Predicate<ChunkHolder> accessible) {
        var session = DmStrictCaptureGuard.session(level.getServer());
        if (session == null || !session.health.getStopping()) return accessible;
        return holder -> rdi$force(holder.getLastAvailable(), true) || accessible.test(holder);
    }
}
