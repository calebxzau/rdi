package calebxzhou.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.DmHelloTicket;
import calebxzau.rdi.mc.client.dm.DmJoinCheck;
import calebxzau.rdi.mc.client.dm.DmJoinGate;
import com.llamalad7.mixinextras.injector.ModifyExpressionValue;
import com.mojang.authlib.GameProfile;
import io.netty.channel.Channel;
import net.minecraft.client.server.IntegratedServer;
import net.minecraft.network.Connection;
import net.minecraft.network.chat.Component;
import net.minecraft.network.protocol.login.ServerboundHelloPacket;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerLoginPacketListenerImpl;
import net.minecraft.world.level.GameType;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

import java.util.UUID;

@Mixin(IntegratedServer.class)
abstract class mDmIntegratedLogin20 {
    @Inject(method = "publishServer", at = @At("HEAD"))
    private void rdi$useRdiAccounts(GameType mode, boolean cheats, int port, CallbackInfoReturnable<Boolean> ci) {
        IntegratedServer server = (IntegratedServer) (Object) this;
        if (DmJoinGate.isHosting(server)) server.setUsesAuthentication(false);
    }
}

@Mixin(ServerLoginPacketListenerImpl.class)
public abstract class mDmServerLogin20 {
    @Shadow @Final private MinecraftServer server;
    @Shadow @Final private Connection connection;
    @Shadow private GameProfile gameProfile;
    @Shadow public abstract void disconnect(Component reason);

    @Unique private ServerboundHelloPacket rdi$pending;
    @Unique private GameProfile rdi$verified;
    @Unique private UUID rdi$session;

    @Inject(method = "handleHello", at = @At("HEAD"), cancellable = true)
    private void rdi$verifyGuest(ServerboundHelloPacket packet, CallbackInfo ci) {
        if (connection.isMemoryConnection()) return;
        if (rdi$pending == packet && rdi$verified != null) {
            rdi$pending = null;
            return;
        }
        if (rdi$pending != null || rdi$verified != null) {
            ci.cancel();
            disconnect(Component.literal("正在验证进房权限，请重新连接"));
            return;
        }
        DmJoinCheck check = DmJoinGate.check(server, ((DmHelloTicket) (Object) packet).rdi$joinTicket());
        if (check == null) return;
        ci.cancel();
        if (check instanceof DmJoinCheck.Refused refused) {
            disconnect(Component.literal(refused.getReason()));
            return;
        }
        DmJoinCheck.Allowed allowed = (DmJoinCheck.Allowed) check;
        GameProfile host = server.getSingleplayerProfile();
        if (host == null || allowed.getPlayerId().equals(host.getId())
                || allowed.getPlayerName().equalsIgnoreCase(host.getName())) {
            disconnect(Component.literal("这个账号正在当房主，不能再以访客身份进入"));
            return;
        }
        rdi$pending = packet;
        rdi$session = DmJoinGate.sessionId(server);
        Channel channel = ((mDmChannel20) connection).rdi$channel();
        DmJoinGate.verifyJoinAccess(server, allowed, result -> channel.eventLoop().execute(() -> {
            ServerLoginPacketListenerImpl listener = (ServerLoginPacketListenerImpl) (Object) this;
            if (!connection.isConnected() || connection.getPacketListener() != listener || rdi$pending != packet) return;
            if (result instanceof DmJoinCheck.Refused refused) {
                disconnect(Component.literal(refused.getReason()));
            } else if (!rdi$sessionCurrent()) {
                disconnect(Component.literal("房间托管连接已变化，请重新加入"));
            } else {
                rdi$verified = new GameProfile(allowed.getPlayerId(), allowed.getPlayerName());
                listener.handleHello(packet);
            }
        }));
    }

    @Unique
    private boolean rdi$sessionCurrent() {
        return rdi$session != null && rdi$session.equals(DmJoinGate.sessionId(server));
    }

    @ModifyExpressionValue(method = "handleHello", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/network/protocol/login/ServerboundHelloPacket;name()Ljava/lang/String;"))
    private String rdi$verifiedName(String submitted) {
        return rdi$verified == null ? submitted : rdi$verified.getName();
    }

    @ModifyExpressionValue(method = "handleHello", at = @At(value = "INVOKE",
            target = "Lnet/minecraft/server/network/ServerLoginPacketListenerImpl;isValidUsername(Ljava/lang/String;)Z"))
    private boolean rdi$allowRdiName(boolean valid) {
        // A signed RDI name or the local host's own name can contain Chinese characters.
        return valid || rdi$verified != null || (connection.isMemoryConnection() && server.getSingleplayerProfile() != null);
    }

    @Inject(method = "handleHello", at = @At("RETURN"))
    private void rdi$verifiedProfile(ServerboundHelloPacket packet, CallbackInfo ci) {
        if (rdi$verified != null) gameProfile = rdi$verified;
    }

    @Inject(method = "handleAcceptedLogin", at = @At("HEAD"), cancellable = true)
    private void rdi$beforeAccept(CallbackInfo ci) {
        rdi$checkSession(ci);
    }

    @Inject(method = "placeNewPlayer", at = @At("HEAD"), cancellable = true)
    private void rdi$beforePlacement(ServerPlayer player, CallbackInfo ci) {
        rdi$checkSession(ci);
    }

    @Unique
    private void rdi$checkSession(CallbackInfo ci) {
        if (connection.isMemoryConnection()) return;
        if (rdi$verified == null && !DmJoinGate.isHosting(server)) return;
        if (rdi$verified == null || !rdi$sessionCurrent() || !rdi$verified.equals(gameProfile)) {
            ci.cancel();
            disconnect(Component.literal("房间托管连接已变化，请重新加入"));
        }
    }

    @ModifyExpressionValue(method = "tick", at = @At(value = "CONSTANT", args = "intValue=600"), require = 0)
    private int rdi$loginTimeout(int ticks) {
        return rdi$session != null ? 2400 : ticks;
    }
}
