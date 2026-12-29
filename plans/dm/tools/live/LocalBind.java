package ipcprobe.mixin;
import ipcprobe.WorldProbe;
import io.netty.util.NetUtil;
import net.minecraft.server.network.ServerConnectionListener;
import java.net.InetAddress;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.ModifyVariable;
@Mixin(ServerConnectionListener.class)
public class LocalBind {
    @ModifyVariable(method="startTcpServerListener", at=@At("HEAD"), argsOnly=true, ordinal=0)
    private InetAddress localAddress(InetAddress address) {
        if (Boolean.getBoolean("probe.verifyPublication")) {
            if (!WorldProbe.checkingLan()) {
                // Reject unsafe listeners before Netty opens them. Never fix a DM bind in this mode.
                if (!NetUtil.LOCALHOST4.equals(address)) throw new IllegalStateException("Unsafe DM bind " + address);
                return address;
            }
            if (address != null && !address.isAnyLocalAddress()) {
                throw new IllegalStateException("Ordinary LAN bind changed to " + address);
            }
        }
        // Keep the ordinary LAN control and legacy Core tests isolated.
        System.out.println("IPC_PROBE LOOPBACK_ONLY 127.0.0.1");
        return NetUtil.LOCALHOST4;
    }
}
