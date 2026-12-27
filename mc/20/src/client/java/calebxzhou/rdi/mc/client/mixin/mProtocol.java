package calebxzhou.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmOutgoingHello20;
import calebxzau.rdi.mc.client.dm.DmOutgoingIntention20;
import calebxzau.rdi.mc.client.DmHelloTicket;
import calebxzau.rdi.mc.client.dm.DmJoinTicketVerifier;
import calebxzhou.rdi.mc.common.RDI;
import net.minecraft.network.ConnectionProtocol;
import net.minecraft.network.FriendlyByteBuf;
import net.minecraft.network.protocol.handshake.ClientIntentionPacket;
import net.minecraft.network.protocol.login.ServerboundHelloPacket;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Mutable;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Constant;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.ModifyConstant;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(ServerboundHelloPacket.class)
class mServerboundHelloPacket implements DmHelloTicket, DmOutgoingHello20 {
    @Unique private String rdi$joinTicket;

    @Override
    public String rdi$joinTicket() {
        return rdi$joinTicket;
    }

    @Override
    public void rdi$setJoinTicket(String ticket) {
        rdi$joinTicket = ticket;
    }

    @Inject(method = "write", at = @At("TAIL"))
    private void rdi$writeJoinTicket(FriendlyByteBuf buf, CallbackInfo ci) {
        if (rdi$joinTicket != null) buf.writeUtf(rdi$joinTicket, DmJoinTicketVerifier.MAX_TICKET_CHARS);
    }

    @Inject(method = "<init>(Lnet/minecraft/network/FriendlyByteBuf;)V", at = @At("TAIL"))
    private void rdi$readJoinTicket(FriendlyByteBuf buf, CallbackInfo ci) {
        if (buf.isReadable()) rdi$joinTicket = buf.readUtf(DmJoinTicketVerifier.MAX_TICKET_CHARS);
    }

    @ModifyConstant(method = {"write", "<init>(Lnet/minecraft/network/FriendlyByteBuf;)V"}, constant = @Constant(intValue = 16))
    private static int rdi$allowChineseNames(int constant) {
        return 64;
    }
}

@Mixin(ClientIntentionPacket.class)
class mClientIntentionPacket implements DmOutgoingIntention20 {
    @Shadow @Final @Mutable private int port;

    @Inject(method = "<init>(Ljava/lang/String;ILnet/minecraft/network/ConnectionProtocol;)V", at = @At("TAIL"))
    private void rdi$defaultHostPort(String hostName, int port, ConnectionProtocol intention, CallbackInfo ci) {
        this.port = RDI.HOST_PORT;
    }

    // Preserve the loader's own host string and FML marker when writing the packet.
    @Override
    public void rdi$setRoutePort(int port) {
        this.port = port;
    }
}
