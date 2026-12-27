package calebxzau.rdi.mc.client.mixin;

import com.mojang.datafixers.util.Either;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.function.Supplier;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.storage.IOWorker;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;
import org.spongepowered.asm.mixin.gen.Invoker;

@Mixin(IOWorker.class)
public interface AccessorDmWorker {
    @Accessor("pendingWrites")
    Map<ChunkPos, ?> rdi$pendingWrites();

    @Invoker("submitTask")
    <T> CompletableFuture<T> rdi$submit(Supplier<Either<T, Exception>> task);
}
