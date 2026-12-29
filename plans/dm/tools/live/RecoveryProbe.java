package ipcprobe;

import calebxzau.rdi.mc.client.dm.DmJoinScreen;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.UUID;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.components.Button;
import net.minecraft.client.gui.screens.DisconnectedScreen;
import net.minecraft.client.gui.screens.TitleScreen;

// Only the isolated test JAR sees this class. Use actual screen callbacks.
final class RecoveryProbe {
    private static boolean done;
    private static boolean checkRefusal = Boolean.getBoolean("probe.loginRefusal");
    private static long refusedAt;

    static void tick(Minecraft mc) throws java.io.IOException {
        if (checkRefusal && mc.screen instanceof DisconnectedScreen screen
                && screen.getNarrationMessage().getString().contains("DM test login refusal")) {
            long now = System.nanoTime();
            if (refusedAt == 0) refusedAt = now;
            if (now - refusedAt >= 3_000_000_000L) {
                checkRefusal = false;
                WorldProbe.report("manual-after-refusal", "login refusal remained visible for three seconds");
                var host = UUID.fromString(System.getProperty("rdi.dm.open"));
                mc.setScreen(new DmJoinScreen(new TitleScreen(), null, host, null));
            }
            return;
        }
        if (mc.screen instanceof TitleScreen && mc.getOverlay() == null && Files.exists(Path.of("manual-rejoin"))) {
            var host = UUID.fromString(Files.readString(Path.of("manual-rejoin")));
            Files.delete(Path.of("manual-rejoin"));
            mc.setScreen(new DmJoinScreen(mc.screen, null, host, null));
            return;
        }
        if (mc.screen instanceof DmJoinScreen && Files.exists(Path.of("left")) && !done) {
            for (var child : mc.screen.children()) {
                if (child instanceof Button button && button.active && button.visible
                        && button.getMessage().getString().equals("接管房间")) {
                    done = true;
                    WorldProbe.report("takeover-pressed", button.getMessage().getString());
                    button.onPress();
                    return;
                }
            }
        }
        if (done || mc.screen == null || !mc.screen.getClass().getSimpleName().equals("DmRecoveryScreen")) return;
        Path request = Path.of("recovery-action");
        if (!Files.isRegularFile(request)) return;
        var action = Files.readString(request).trim();
        var label = switch (action) {
            case "upload" -> "恢复本地存档并上传";
            case "cloud" -> "使用云端存档";
            case "local" -> "尝试恢复本地存档";
            case "preserve" -> "使用房主存档";
            default -> throw new IllegalStateException("unknown recovery choice");
        };
        done = true;
        for (var child : mc.screen.children()) {
            if (child instanceof Button button && button.active && button.getMessage().getString().startsWith(label)) {
                WorldProbe.report("recovery-selected", action + " " + mc.screen.getTitle().getString());
                button.onPress();
                return;
            }
        }
        WorldProbe.report("failed", "missing recovery choice " + action);
    }
}
