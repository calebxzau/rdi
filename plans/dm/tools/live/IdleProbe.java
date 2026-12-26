package ipcprobe;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.concurrent.TimeUnit;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.screens.PauseScreen;
import net.minecraft.core.BlockPos;
import net.minecraft.core.SectionPos;
import net.minecraft.server.MinecraftServer;
import net.minecraft.world.level.block.Blocks;

/** One guest enters Minecraft's pause screen, then checks the normal server-side restore. */
final class IdleProbe {
    private static final BlockPos MARK = new BlockPos(2, -60, 1);
    private static final boolean ENABLED = Boolean.getBoolean("probe.idle");
    private static long opened;
    private static long observed;
    private static boolean resumed;
    private static boolean complete;
    private static boolean placed;

    static void guest(Minecraft mc) throws IOException {
        if (!ENABLED || complete || mc.isLocalServer() || mc.player == null || mc.level == null) return;
        if (opened == 0) {
            if (mc.screen != null || mc.getOverlay() != null || !mc.level.getChunkSource().hasChunk(
                    SectionPos.blockToSectionCoord(MARK.getX()), SectionPos.blockToSectionCoord(MARK.getZ()))) return;
            mc.setScreen(new PauseScreen(true));
            opened = System.nanoTime();
            WorldProbe.report("away-start", Long.toString(System.currentTimeMillis()));
        } else if (!resumed) {
            if (!(mc.screen instanceof PauseScreen)) throw new IllegalStateException("pause interrupted");
            if (System.nanoTime() - opened < TimeUnit.SECONDS.toNanos(12)) return;
            if (!Files.isRegularFile(Path.of("..", "host", "away-changed"))
                    || mc.level.getBlockState(MARK).is(Blocks.DIAMOND_BLOCK)) {
                WorldProbe.report("failed", "idle block update was not held");
                return;
            }
            mc.setScreen(null);
            resumed = true;
            WorldProbe.report("away-end", Long.toString(System.currentTimeMillis()));
        } else if (mc.level.getBlockState(MARK).is(Blocks.DIAMOND_BLOCK)) {
            complete = true;
            WorldProbe.report("away-restored", Long.toString(System.currentTimeMillis()));
        }
    }

    static void host(MinecraftServer server) {
        if (!ENABLED || placed) return;
        if (observed == 0) {
            if (Files.isRegularFile(Path.of("..", "guest", "away-start"))) observed = System.nanoTime();
        } else if (System.nanoTime() - observed >= TimeUnit.SECONDS.toNanos(6)) {
            placed = true;
            server.overworld().setBlockAndUpdate(MARK, Blocks.DIAMOND_BLOCK.defaultBlockState());
            WorldProbe.report("away-changed", Long.toString(System.currentTimeMillis()));
        }
    }
}
