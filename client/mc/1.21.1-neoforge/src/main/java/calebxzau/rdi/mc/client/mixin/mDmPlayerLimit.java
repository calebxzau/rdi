package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmJoinGate;
import com.llamalad7.mixinextras.injector.ModifyExpressionValue;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.players.PlayerList;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;

@Mixin(PlayerList.class)
public abstract class mDmPlayerLimit {
    @Shadow public abstract MinecraftServer getServer();

    // IntegratedPlayerList counts the local owner in its eight slots. A ready
    // DM host needs eight visitor slots in addition to that owner.
    @ModifyExpressionValue(
        method = {"canPlayerLogin", "getMaxPlayers"},
        at = @At(value = "FIELD", target = "Lnet/minecraft/server/players/PlayerList;maxPlayers:I"),
        require = 2
    )
    private int rdi$dmPlayerLimit(int original) {
        return original == 8 && DmJoinGate.sessionId(getServer()) != null ? 9 : original;
    }
}
