package ipcprobe.mixin;
import net.minecraft.server.network.ServerConnectionListener;
import java.net.InetAddress;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.ModifyVariable;
@Mixin(ServerConnectionListener.class)
public class LocalBind {
    @ModifyVariable(method="startTcpServerListener", at=@At("HEAD"), argsOnly=true, ordinal=0)
    private InetAddress localAddress(InetAddress address) throws java.net.UnknownHostException {
        // DmHostTunnel connects to IPv4 even if the JDK prefers ::1.
        System.out.println("IPC_PROBE LOOPBACK_ONLY 127.0.0.1");
        return InetAddress.getByAddress(new byte[]{127, 0, 0, 1});
    }
}
