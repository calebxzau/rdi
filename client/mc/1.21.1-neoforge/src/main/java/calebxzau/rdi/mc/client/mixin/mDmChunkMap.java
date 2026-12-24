package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import calebxzau.rdi.mc.syncchunk.SyncChunkKey;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import java.util.function.Predicate;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ImposterProtoChunk;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.storage.RegionStorageInfo;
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
        var info = new RegionStorageInfo(session.root.getFileName().toString(), level.dimension(), "chunk");
        try (var scope = DmStrictCaptureGuard.chunk(info, chunk.getPos())) {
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

    @ModifyArg(method = "name=/^lambda[$]scheduleUnload[$][0-9]+$/", require = 1, allow = 1, at = @At(value = "INVOKE",
        target = "Lnet/minecraft/server/level/ChunkMap;save(Lnet/minecraft/world/level/chunk/ChunkAccess;)Z"), index = 0)
    private ChunkAccess rdi$unload(ChunkAccess chunk) {
        rdi$force(chunk, false);
        return chunk;
    }

    // Only the list construction, never the do/while save predicate.
    @ModifyArg(method = "saveAllChunks", at = @At(value = "INVOKE",
        target = "Ljava/util/stream/Stream;filter(Ljava/util/function/Predicate;)Ljava/util/stream/Stream;", ordinal = 0), index = 0)
    private Predicate<ChunkHolder> rdi$flush(Predicate<ChunkHolder> accessible) {
        var session = DmStrictCaptureGuard.session(level.getServer());
        if (session == null || !session.health.getStopping()) return accessible;
        return holder -> rdi$force(holder.getLatestChunk(), true) || accessible.test(holder);
    }
}
