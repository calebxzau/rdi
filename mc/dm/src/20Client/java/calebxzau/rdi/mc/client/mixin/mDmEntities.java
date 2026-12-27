package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.chunk.storage.EntityStorage;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.entity.ChunkEntities;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;

@Mixin(EntityStorage.class)
public abstract class mDmEntities {
    @Shadow @Final private ServerLevel level;

    @WrapMethod(method = "storeEntities")
    private void rdi$save(ChunkEntities<Entity> entities, Operation<Void> original) {
        try (var scope = DmStrictCaptureGuard.chunk(level, "entities", entities.getPos())) {
            original.call(entities);
            if (scope != null) {
                if (entities.isEmpty()) scope.emptyEntities();
                scope.success();
            }
        }
    }
}
