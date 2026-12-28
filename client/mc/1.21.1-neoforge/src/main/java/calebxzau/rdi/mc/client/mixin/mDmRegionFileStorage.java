package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.chunkcache.ClientRegionZstd;
import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Shadow;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import net.minecraft.client.Minecraft;
import net.minecraft.world.level.chunk.storage.RegionFile;
import net.minecraft.world.level.chunk.storage.RegionFileStorage;
import net.minecraft.world.level.chunk.storage.RegionStorageInfo;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;

import java.io.IOException;
import java.nio.file.Path;

@Mixin(RegionFileStorage.class)
public abstract class mDmRegionFileStorage {
    @Shadow @Final private Path folder;

    // IOWorker logs and swallows exceptions from storage.close().
    @WrapMethod(method = "close")
    private void rdi$close(Operation<Void> original) {
        boolean closed = false;
        try {
            original.call();
            closed = true;
        } finally {
            if (!closed) DmStrictCaptureGuard.storageCloseFailed(folder);
        }
    }

    @WrapOperation(method = "getRegionFile", at = @At(value = "NEW",
            target = "(Lnet/minecraft/world/level/chunk/storage/RegionStorageInfo;Ljava/nio/file/Path;Ljava/nio/file/Path;Z)Lnet/minecraft/world/level/chunk/storage/RegionFile;"))
    private RegionFile rdi$hostCompression(RegionStorageInfo info, Path path, Path folder, boolean sync,
                                          Operation<RegionFile> original) throws IOException {
        var hosting = Minecraft.getInstance().gameDirectory.toPath().toAbsolutePath().normalize().resolve("rdi/dm/hosting");
        if (path.toAbsolutePath().normalize().startsWith(hosting)) {
            return new RegionFile(info, path, folder, ClientRegionZstd.version(), sync);
        }
        return original.call(info, path, folder, sync);
    }
}
