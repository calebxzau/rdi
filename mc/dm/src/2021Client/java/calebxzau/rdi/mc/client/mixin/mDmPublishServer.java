package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmJoinGate;
import com.llamalad7.mixinextras.injector.v2.WrapWithCondition;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import io.netty.util.NetUtil;
import net.minecraft.client.server.IntegratedServer;
import net.minecraft.client.server.LanServerPinger;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.ModifyArg;

import java.net.InetAddress;

@Mixin(IntegratedServer.class)
public abstract class mDmPublishServer {
    @ModifyArg(method = "publishServer", index = 0, at = @At(value = "INVOKE",
            target = "Lnet/minecraft/server/network/ServerConnectionListener;startTcpServerListener(Ljava/net/InetAddress;I)V"))
    private InetAddress rdi$dmListenAddress(InetAddress address) {
        return DmJoinGate.isHosting((IntegratedServer) (Object) this) ? NetUtil.LOCALHOST4 : address;
    }

    // The constructor already opens a UDP socket. Vanilla accepts a null pinger on shutdown.
    @WrapOperation(method = "publishServer", at = @At(value = "NEW",
            target = "(Ljava/lang/String;Ljava/lang/String;)Lnet/minecraft/client/server/LanServerPinger;"))
    private LanServerPinger rdi$dmLanPinger(String motd, String port, Operation<LanServerPinger> original) {
        return DmJoinGate.isHosting((IntegratedServer) (Object) this) ? null : original.call(motd, port);
    }

    // Thread.start has no game mapping. The owner name changes between loaders.
    @WrapWithCondition(method = "publishServer", at = @At(value = "INVOKE", target = "start()V", remap = false),
            require = 1, allow = 1)
    private boolean rdi$startLanPinger(LanServerPinger pinger) {
        return pinger != null;
    }
}
