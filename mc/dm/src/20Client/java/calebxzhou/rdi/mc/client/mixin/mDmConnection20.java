package calebxzhou.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmLoginWire20;
import calebxzau.rdi.mc.client.dm.DmOutgoingHello20;
import calebxzau.rdi.mc.client.dm.DmOutgoingIntention20;
import calebxzau.rdi.mc.client.dm.DmServerData;
import net.minecraft.client.multiplayer.ServerData;
import net.minecraft.network.Connection;
import net.minecraft.network.PacketListener;
import net.minecraft.network.PacketSendListener;
import net.minecraft.network.chat.Component;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.handshake.ClientIntentionPacket;
import net.minecraft.network.protocol.login.ServerboundHelloPacket;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(Connection.class)
public abstract class mDmConnection20 {
    @Shadow public abstract PacketListener getPacketListener();
    @Shadow public abstract void disconnect(Component reason);

    // ConnectScreen installs this connection's listener before sending the intention and hello.
    // The encoder runs later on Netty, so both packets must carry their own connection's data.
    @Inject(method = "send(Lnet/minecraft/network/protocol/Packet;Lnet/minecraft/network/PacketSendListener;)V",
            at = @At("HEAD"), cancellable = true)
    private void rdi$bindLogin(Packet<?> packet, PacketSendListener callback, CallbackInfo ci) {
        if (!(getPacketListener() instanceof mDmHandshake20 login)) return;
        ServerData data = login.rdi$serverData();
        if (packet instanceof ClientIntentionPacket intention) {
            ((DmOutgoingIntention20) packet).rdi$setRoutePort(DmLoginWire20.routePort(data, intention.getPort()));
        } else if (packet instanceof ServerboundHelloPacket && data instanceof DmServerData dm) {
            String ticket = dm.takeJoinTicket();
            if (ticket == null) {
                ci.cancel();
                disconnect(Component.literal("进入房间的凭证已失效，请重新加入"));
                return;
            }
            ((DmOutgoingHello20) packet).rdi$setJoinTicket(ticket);
        }
    }
}
