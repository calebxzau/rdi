package calebxzhou.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmPacketExtensions20;
import io.netty.buffer.ByteBuf;
import io.netty.channel.ChannelHandlerContext;
import net.minecraft.network.PacketEncoder;
import net.minecraft.network.protocol.Packet;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(PacketEncoder.class)
public abstract class mDmPacketEncoder20 {
    @Inject(method = "encode(Lio/netty/channel/ChannelHandlerContext;Lnet/minecraft/network/protocol/Packet;Lio/netty/buffer/ByteBuf;)V",
            at = @At("RETURN"))
    private void rdi$recordPacket(ChannelHandlerContext context, Packet<?> packet, ByteBuf output, CallbackInfo ci) {
        DmPacketExtensions20.encoded(context, packet, output);
    }
}
