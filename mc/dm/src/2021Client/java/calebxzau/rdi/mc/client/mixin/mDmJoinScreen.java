package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmConnectAttempt;
import calebxzau.rdi.mc.client.dm.DmConnectScreenAttempt;
import calebxzau.rdi.mc.client.dm.DmJoinTransport;
import io.netty.channel.ChannelFuture;
import net.minecraft.client.gui.screens.ConnectScreen;
import net.minecraft.network.Connection;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;

@Mixin(ConnectScreen.class)
public abstract class mDmJoinScreen implements DmConnectScreenAttempt {
    @Shadow volatile boolean aborted;
    @Shadow ChannelFuture channelFuture;
    @Shadow volatile Connection connection;

    @Override
    public boolean networkFailure(boolean dnsFailure) {
        if (aborted) return false;
        ChannelFuture attempt = channelFuture;
        if (connection != null) {
            boolean closed = attempt != null && attempt.isSuccess() && !attempt.channel().isOpen();
            return ((DmConnectAttempt) connection).networkFailure(closed);
        }
        return attempt == null ? dnsFailure : DmJoinTransport.isNetworkError(attempt.cause());
    }
}
