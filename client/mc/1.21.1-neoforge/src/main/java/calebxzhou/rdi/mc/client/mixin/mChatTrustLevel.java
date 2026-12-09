package calebxzhou.rdi.mc.client.mixin;

import net.minecraft.client.GuiMessageTag;
import net.minecraft.client.multiplayer.chat.ChatTrustLevel;
import net.minecraft.network.chat.PlayerChatMessage;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/**
 * No grey 「不安全」 marker beside player chat: RDI accounts never sign chat, so in single-player
 * worlds and DM rooms every other player's message would carry it. The 「已修改」 marker stays.
 */
@Mixin(ChatTrustLevel.class)
public abstract class mChatTrustLevel {
    @Inject(method = "createTag", at = @At("HEAD"), cancellable = true)
    private void rdi$noNotSecureTag(PlayerChatMessage chatMessage, CallbackInfoReturnable<GuiMessageTag> cir) {
        if ((Object) this == ChatTrustLevel.NOT_SECURE) {
            cir.setReturnValue(null);
        }
    }
}
