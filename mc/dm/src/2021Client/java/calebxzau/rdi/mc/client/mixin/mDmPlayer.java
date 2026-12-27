package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmStrictCaptureGuard;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import java.io.File;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.level.storage.PlayerDataStorage;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(PlayerDataStorage.class)
public abstract class mDmPlayer {
    @Shadow @Final private File playerDir;

    @WrapMethod(method = "save")
    private void rdi$save(Player player, Operation<Void> original) {
        try (var scope = DmStrictCaptureGuard.file(playerDir.toPath().resolve(player.getStringUUID() + ".dat"))) {
            original.call(player);
            if (scope != null) scope.success();
        }
    }

    @Inject(method = "save", at = @At(value = "INVOKE", target = "Lorg/slf4j/Logger;warn(Ljava/lang/String;Ljava/lang/Object;)V"))
    private void rdi$error(CallbackInfo ci) {
        DmStrictCaptureGuard.error(false);
    }
}
