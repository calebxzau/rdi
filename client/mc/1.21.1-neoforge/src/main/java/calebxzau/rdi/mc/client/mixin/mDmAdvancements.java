package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import java.nio.file.Path;
import net.minecraft.server.PlayerAdvancements;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(PlayerAdvancements.class)
public abstract class mDmAdvancements {
    @Shadow @Final private Path playerSavePath;

    @WrapMethod(method = "save")
    private void rdi$save(Operation<Void> original) {
        try (var scope = DmStrictCaptureGuard.file(playerSavePath)) {
            original.call();
            if (scope != null) scope.success();
        }
    }

    @Inject(method = "save", at = @At(value = "INVOKE", target = "Lorg/slf4j/Logger;error(Ljava/lang/String;Ljava/lang/Object;Ljava/lang/Object;)V"))
    private void rdi$error(CallbackInfo ci) {
        DmStrictCaptureGuard.error(false);
    }
}
