package calebxzhou.rdi.mc.client.mixin;

import net.minecraft.client.multiplayer.ClientPacketListener;
import net.minecraft.network.protocol.game.ClientboundLoginPacket;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/**
 * calebxzhou @ 2024-06-14 17:10
 *
 * Hides the 「聊天消息无法验证」 toast on join. RDI accounts have no Mojang chat keys, so every
 * server they play on is "insecure".
 *
 * This used to overwrite {@code enforcesSecureChat()} to return true, which also made the client
 * drop every unsigned player message ({@code SignedMessageValidator.REJECT_ALL}, shown as
 * 「聊天验证错误」). RDI hosts never noticed, as their host mod sends chat as system messages, but
 * single-player worlds and DM rooms send vanilla player chat. Only the toast is suppressed now;
 * chat verification stays vanilla.
 */
@Mixin(ClientPacketListener.class)
public abstract class mChat {
    @Shadow
    private boolean seenInsecureChatWarning;

    @Inject(method = "handleLogin", at = @At("HEAD"))
    private void rdi$skipInsecureChatToast(ClientboundLoginPacket packet, CallbackInfo ci) {
        this.seenInsecureChatWarning = true;
    }
}
