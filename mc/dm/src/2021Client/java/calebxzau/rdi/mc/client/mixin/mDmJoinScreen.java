package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmConnectAttempt;
import calebxzau.rdi.mc.client.dm.DmJoinTransport;
import io.netty.channel.ChannelFuture;
import net.minecraft.client.gui.screens.ConnectScreen;
import net.minecraft.network.Connection;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;

@Mixin(ConnectScreen.class)
public abstract class mDmJoinScreen implements DmConnectAttempt {
    @Shadow volatile boolean aborted;
    @Shadow ChannelFuture channelFuture;
    @Shadow volatile Connection connection;

    @Override
    public boolean networkFailure() {
        if (aborted) return false;
        if (connection != null) return ((DmConnectAttempt) connection).networkFailure();
        return channelFuture != null && DmJoinTransport.isNetworkError(channelFuture.cause());
    }
}
