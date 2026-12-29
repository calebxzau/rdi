package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmJoinResolution;
import com.llamalad7.mixinextras.injector.ModifyExpressionValue;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import com.llamalad7.mixinextras.sugar.Local;
import net.minecraft.client.multiplayer.resolver.ResolvedServerAddress;
import net.minecraft.client.multiplayer.resolver.ServerAddress;
import net.minecraft.client.multiplayer.resolver.ServerNameResolver;
import net.minecraft.client.multiplayer.resolver.ServerRedirectHandler;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;

import java.util.Optional;

@Mixin(ServerNameResolver.class)
public abstract class mDmJoinResolver {
    // Vanilla reaches the redirect lookup only after AddressCheck accepts the original address.
    @WrapOperation(method = "resolveAddress", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/client/multiplayer/resolver/ServerRedirectHandler;lookupRedirect(Lnet/minecraft/client/multiplayer/resolver/ServerAddress;)Ljava/util/Optional;"))
    private Optional<ServerAddress> rdi$recordLookup(ServerRedirectHandler handler, ServerAddress address,
            Operation<Optional<ServerAddress>> original, @Local Optional<ResolvedServerAddress> resolved) {
        Optional<ServerAddress> redirect = original.call(handler, address);
        ((DmJoinResolution) (Object) address).setDnsFailure(resolved.isEmpty() && redirect.isEmpty());
        return redirect;
    }

    // Observe the SRV lookup before AddressCheck filters a resolved but blocked destination.
    @ModifyExpressionValue(method = "resolveAddress", at = @At(value = "INVOKE", ordinal = 1,
            target = "Lnet/minecraft/client/multiplayer/resolver/ServerAddressResolver;resolve(Lnet/minecraft/client/multiplayer/resolver/ServerAddress;)Ljava/util/Optional;"))
    private Optional<ResolvedServerAddress> rdi$recordRedirect(Optional<ResolvedServerAddress> resolved,
            @Local(argsOnly = true) ServerAddress address) {
        ((DmJoinResolution) (Object) address).setDnsFailure(resolved.isEmpty());
        return resolved;
    }
}
