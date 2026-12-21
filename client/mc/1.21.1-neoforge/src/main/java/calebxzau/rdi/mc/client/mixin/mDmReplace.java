package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import net.minecraft.Util;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

@Mixin(Util.class)
public abstract class mDmReplace {

    @Inject(method = "safeReplaceOrMoveFile", at = @At("RETURN"))
    private static void rdi$replace(CallbackInfoReturnable<Boolean> ci) {
        if (!ci.getReturnValueZ()) DmStrictCaptureGuard.error(false);
    }
}
