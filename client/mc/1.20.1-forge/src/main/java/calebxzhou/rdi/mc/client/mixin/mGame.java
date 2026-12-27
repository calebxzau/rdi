package calebxzhou.rdi.mc.client.mixin;

import calebxzau.mc.common2021.RdiWindow;
import calebxzau.rdi.mc.client.dm.DmLifecycle20;
import calebxzau.rdi.mc.ipc.GameIpc;
import net.minecraft.CrashReport;
import calebxzau.rdi.media.MediaLibrary;
import net.minecraft.Util;
import net.minecraft.client.Minecraft;
import net.minecraft.client.resources.sounds.SimpleSoundInstance;
import net.minecraft.resources.ResourceLocation;
import net.minecraft.sounds.SoundEvent;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

import java.util.concurrent.CompletableFuture;

/**
 * calebxzhou @ 2026-01-01 13:13
 */
@Mixin(Minecraft.class)
public class mGame {
    @Unique
    private static final Logger RDI$LOGGER = LoggerFactory.getLogger("rdi-startup-sound");

    @Inject(method = "onGameLoadFinished", at = @At("TAIL"))
    private void RDI$playStartupSound(CallbackInfo ci) {
        Minecraft minecraft = (Minecraft) (Object) this;
        CompletableFuture.runAsync(MediaLibrary::load, Util.backgroundExecutor())
                .whenComplete((ignored, error) -> minecraft.execute(() -> {
                    if (error != null) {
                        RDI$LOGGER.error("启动音效Opus warm-up失败", error);
                        return;
                    }
                    SoundEvent sound = SoundEvent.createVariableRangeEvent(
                            ResourceLocation.fromNamespaceAndPath("rdi", "mc_start")
                    );
                    minecraft.getSoundManager().play(SimpleSoundInstance.forUI(sound, 1.0F, 1.0F));
                }));
    }

    @Inject(method = "onGameLoadFinished", at = @At("TAIL"))
    private void rdi$applyWindowProperties(CallbackInfo ci) {
        RdiWindow.apply(((Minecraft) (Object) this).getWindow(), !Minecraft.ON_OSX);
        GameIpc.ready();
    }

    @Inject(method = "tick", at = @At("TAIL"))
    private void rdi$publishGameState(CallbackInfo ci) {
        GameIpc.tick();
    }

    @Inject(method = "crash", at = {
            @At(value = "INVOKE", target = "Lnet/minecraft/server/Bootstrap;realStdoutPrintln(Ljava/lang/String;)V", ordinal = 1),
            @At(value = "INVOKE", target = "Lnet/minecraft/server/Bootstrap;realStdoutPrintln(Ljava/lang/String;)V", ordinal = 2),
            @At(value = "INVOKE", target = "Lnet/minecraft/server/Bootstrap;realStdoutPrintln(Ljava/lang/String;)V", ordinal = 3)
    })
    private static void rdi$reportCrash(CrashReport report, CallbackInfo ci) {
        var saved = report.getSaveFile();
        GameIpc.crash(report.getTitle(), saved == null ? null : saved.getAbsolutePath().toString());
    }

    @Inject(method = "destroy", at = @At("HEAD"))
    private void rdi$beginShutdown(CallbackInfo ci) {
        DmLifecycle20.beginShutdown();
    }

    @Inject(method = "close", at = @At("TAIL"))
    private void rdi$finishShutdown(CallbackInfo ci) {
        DmLifecycle20.finishShutdown();
    }

    @Inject(method = "createTitle", at = @At("HEAD"), cancellable = true)
    private void rdi$customWindowTitle(CallbackInfoReturnable<String> cir) {
        String title = RdiWindow.getTitle();
        if (title != null) {
            cir.setReturnValue(title);
        }
    }
}
