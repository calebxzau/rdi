package calebxzau.rdi.mc.v20.fabric.mixin;

import calebxzau.rdi.mc.client.syncchunk.SyncChunkService;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import net.minecraft.core.BlockPos;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.item.BlockItem;
import net.minecraft.world.item.context.BlockPlaceContext;
import net.minecraft.world.level.block.state.BlockState;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;

@Mixin(BlockItem.class)
abstract class mDmFabricPlacement20 {
    @WrapOperation(method = "place", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/world/item/BlockItem;placeBlock(Lnet/minecraft/world/item/context/BlockPlaceContext;Lnet/minecraft/world/level/block/state/BlockState;)Z"))
    private boolean rdi$recordPlacement(BlockItem item, BlockPlaceContext context, BlockState state, Operation<Boolean> original) {
        if (!(context.getPlayer() instanceof ServerPlayer player) || !SyncChunkService.INSTANCE.isDmHost(player)) {
            return original.call(item, context, state);
        }
        BlockPos pos = context.getClickedPos();
        BlockState previous = context.getLevel().getBlockState(pos);
        boolean success = original.call(item, context, state);
        if (success) SyncChunkService.INSTANCE.recordPlacement(player, pos, previous, context.getLevel().getBlockState(pos));
        return success;
    }
}
