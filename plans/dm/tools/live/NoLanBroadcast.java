package ipcprobe.mixin;

import java.net.DatagramSocket;
import net.minecraft.client.server.LanServerPinger;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/** LocalBind confines TCP to loopback. Do not announce these test worlds on the LAN. */
@Mixin(LanServerPinger.class)
public class NoLanBroadcast {
    @Shadow @Final private DatagramSocket socket;

    @Inject(method = "run", at = @At("HEAD"), cancellable = true)
    private void probe$disableLanPings(CallbackInfo ci) {
        socket.close();
        ci.cancel();
    }
}
