package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmConnectAttempt;
import calebxzau.rdi.mc.client.dm.DmJoinTransport;
import io.netty.channel.ChannelHandlerContext;
import net.minecraft.network.Connection;
import net.minecraft.network.protocol.Packet;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(Connection.class)
public abstract class mDmJoinConnection implements DmConnectAttempt {
    @Unique private final DmJoinTransport rdi$transport = new DmJoinTransport();

    @Inject(method = "channelRead0", at = @At("HEAD"))
    private void rdi$receivedPacket(ChannelHandlerContext context, Packet<?> packet, CallbackInfo ci) {
        rdi$transport.receivedPacket();
    }

    @Inject(method = "disconnect", at = @At("HEAD"))
    private void rdi$disconnect(CallbackInfo ci) {
        rdi$transport.disconnect();
    }

    @Inject(method = "channelInactive", at = @At("HEAD"))
    private void rdi$closed(ChannelHandlerContext context, CallbackInfo ci) {
        rdi$transport.failed(null);
    }

    @Inject(method = "exceptionCaught", at = @At("HEAD"))
    private void rdi$exception(ChannelHandlerContext context, Throwable error, CallbackInfo ci) {
        rdi$transport.failed(error);
    }

    @Override
    public boolean networkFailure(boolean channelClosed) {
        return rdi$transport.networkFailure(channelClosed);
    }
}
