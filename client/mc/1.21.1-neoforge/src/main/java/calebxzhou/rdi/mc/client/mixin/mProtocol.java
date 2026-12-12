package calebxzhou.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.DmHelloTicket;
import calebxzau.rdi.mc.client.dm.DmJoinCheck;
import calebxzau.rdi.mc.client.dm.DmJoinGate;
import calebxzau.rdi.mc.client.dm.DmJoinTicketVerifier;
import calebxzau.rdi.mc.client.dm.DmParticipantSession;
import calebxzhou.rdi.mc.common.RDI;
import com.llamalad7.mixinextras.injector.ModifyExpressionValue;
import com.mojang.authlib.GameProfile;
import net.minecraft.client.server.IntegratedServer;
import net.minecraft.network.Connection;
import net.minecraft.network.FriendlyByteBuf;
import net.minecraft.network.chat.Component;
import calebxzau.rdi.mc.client.dm.DmServerData;
import net.minecraft.network.ClientboundPacketListener;
import com.llamalad7.mixinextras.sugar.Local;
import net.minecraft.network.protocol.login.ServerboundHelloPacket;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.network.ServerLoginPacketListenerImpl;
import net.minecraft.world.level.GameType;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.*;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/**
 * calebxzhou @ 2025-10-21 10:33
 */
@Mixin(ServerboundHelloPacket.class)
class mServerboundHelloPacket implements DmHelloTicket {
    @Unique
    private String rdi$joinTicket;

    // Only connections to a DM room have a ticket, so other servers see the plain vanilla packet.
    @Inject(method = "write", at = @At("TAIL"))
    private void RDI$WriteJoinTicket(FriendlyByteBuf buf, CallbackInfo ci) {
        String ticket = DmParticipantSession.takeHelloTicket();
        if (ticket != null) buf.writeUtf(ticket, DmJoinTicketVerifier.MAX_TICKET_CHARS);
    }

    @Inject(method = "<init>(Lnet/minecraft/network/FriendlyByteBuf;)V", at = @At("TAIL"))
    private void RDI$ReadJoinTicket(FriendlyByteBuf buf, CallbackInfo ci) {
        if (buf.isReadable()) rdi$joinTicket = buf.readUtf(DmJoinTicketVerifier.MAX_TICKET_CHARS);
    }

    @Override
    public String rdi$joinTicket() {
        return rdi$joinTicket;
    }

    @ModifyConstant(method = "write",constant = @Constant(intValue = 16))
    private static int RDI$WiderLengthForChineseName(int constant){
        return 64;
    }

    // The integrated server reads guests' hellos too, e.g. in a DM room.
    @ModifyConstant(method = "<init>(Lnet/minecraft/network/FriendlyByteBuf;)V", constant = @Constant(intValue = 16))
    private static int RDI$WiderReadLengthForChineseName(int constant){
        return 64;
    }
}
/**
 * Worlds opened to others (DM rooms, LAN) skip the Mojang session check: players have RDI accounts,
 * and {@link mServerLoginPacketListener} takes their id from the hello packet instead.
 */
@Mixin(IntegratedServer.class)
class mIntegratedServerOffline {
    @Inject(method = "publishServer", at = @At("HEAD"))
    private void RDI$OfflineWhenPublished(GameType gameMode, boolean cheats, int port, CallbackInfoReturnable<Boolean> cir) {
        ((IntegratedServer) (Object) this).setUsesAuthentication(false);
    }
}
/**
 * The integrated server's side of logging in, used when other players join a DM room or a LAN world:
 * guests keep their RDI player id, as on RDI servers, instead of an offline id derived from the name.
 */
@Mixin(ServerLoginPacketListenerImpl.class)
abstract class mServerLoginPacketListener {
    @Shadow
    @Final
    MinecraftServer server;
    @Shadow
    @Final
    Connection connection;
    @Unique
    private GameProfile rdi$submittedProfile;
    @Unique
    private ServerboundHelloPacket rdi$pendingHello;
    @Unique
    private GameProfile rdi$verifiedMember;


    @Shadow
    public abstract void disconnect(Component reason);

    // The host's own memory connection keeps the singleplayer profile, which carries the skin.
    // A guest with the host's id would kick the host out of their own world.
    @Inject(method = "handleHello", at = @At("HEAD"), cancellable = true)
    private void RDI$CaptureSubmittedId(ServerboundHelloPacket packet, CallbackInfo ci) {
        if (connection.isMemoryConnection()) return;
        GameProfile submitted;
        if (rdi$pendingHello == packet && rdi$verifiedMember != null) {
            submitted = rdi$verifiedMember;
            rdi$pendingHello = null;
            rdi$verifiedMember = null;
        } else {
            if (rdi$pendingHello != null) {
                ci.cancel();
                disconnect(Component.literal("正在验证房间成员，请重新连接"));
                return;
            }
            // In a DM host the signed ticket decides who the guest is.
            DmJoinCheck check = DmJoinGate.check(server, ((DmHelloTicket) (Object) packet).rdi$joinTicket());
            if (check instanceof DmJoinCheck.Refused refused) {
                ci.cancel();
                disconnect(Component.literal(refused.getReason()));
                return;
            }
            if (check instanceof DmJoinCheck.Allowed allowed) {
                ci.cancel();
                rdi$pendingHello = packet;
                var session = DmJoinGate.sessionId(server);
                DmJoinGate.verifyMembership(server, allowed, result -> connection.channel().eventLoop().execute(() -> {
                    var listener = (ServerLoginPacketListenerImpl) (Object) this;
                    if (!connection.isConnected() || connection.getPacketListener() != listener || rdi$pendingHello != packet) {
                        return;
                    }
                    if (result instanceof DmJoinCheck.Refused refused) {
                        disconnect(Component.literal(refused.getReason()));
                    } else if (session == null || !session.equals(DmJoinGate.sessionId(server))) {
                        disconnect(Component.literal("房间托管连接已变化，请重新加入"));
                    } else {
                        rdi$verifiedMember = new GameProfile(allowed.getPlayerId(), allowed.getPlayerName());
                        listener.handleHello(packet);
                    }
                }));
                return;
            }
            submitted = new GameProfile(packet.profileId(), packet.name());
        }
        GameProfile host = server.getSingleplayerProfile();
        if (host != null && submitted.getId().equals(host.getId())) {
            disconnect(Component.literal("这个账号正在当房主，不能再以访客身份进入"));
            ci.cancel();
            return;
        }
        rdi$submittedProfile = submitted;
    }

    // Every way in ends here, with or without a session check, so the offline id derived from the name never sticks.
    @ModifyVariable(method = "startClientVerification", at = @At("HEAD"), argsOnly = true)
    private GameProfile RDI$UseSubmittedId(GameProfile profile) {
        return rdi$submittedProfile != null ? rdi$submittedProfile : profile;
    }

    // 120 seconds instead of 30, so a slow link can finish logging in. Optional and chainable, since
    // network mods such as Connectivity modify the same constant.
    @ModifyExpressionValue(method = "tick", at = @At(value = "CONSTANT", args = "intValue=600"), require = 0)
    private int RDI$LoginTimeoutTicks(int ticks) {
        return 2400;
    }
}

@Mixin(Connection.class)
class mHandshakeRoutePort {
    @ModifyVariable(method = "initiateServerboundConnection", at = @At("HEAD"), argsOnly = true, ordinal = 0)
    private int rdi$routePort(int port, @Local(argsOnly = true) ClientboundPacketListener listener) {
        if (listener instanceof DmLoginServerAccessor login && login.rdi$getServerData() instanceof DmServerData dm) {
            return dm.getRoutePort();
        }
        return RDI.HOST_PORT;
    }
}
