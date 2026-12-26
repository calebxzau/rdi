package ipcprobe;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import net.minecraft.client.Minecraft;
import net.neoforged.api.distmarker.Dist;
import net.neoforged.bus.api.SubscribeEvent;
import net.neoforged.fml.common.EventBusSubscriber;
import net.neoforged.neoforge.client.event.RenderFrameEvent;

@EventBusSubscriber(modid="rdi", value=Dist.CLIENT)
public class FrameProbe {
    private static final long PID = ProcessHandle.current().pid();
    private static final StringBuilder batch = new StringBuilder();
    private static long previous;
    private static long lastFlush;

    @SubscribeEvent
    public static void onFrame(RenderFrameEvent.Post event) throws IOException {
        if (!Boolean.getBoolean("probe.measure")) return;
        var game = Minecraft.getInstance();
        long now = System.nanoTime();
        if (previous == 0) {
            Files.writeString(Path.of("ipc-" + PID), System.getProperty("rdi.ipc.port"));
            var recordings = jdk.jfr.FlightRecorder.getFlightRecorder().getRecordings();
            recordings.getFirst().setDestination(Path.of("recordings", PID + ".jfr"));
        } else if (game.level != null) {
            batch.append(System.currentTimeMillis()).append(',').append(now - previous).append('\n');
        }
        previous = now;
        if (now - lastFlush >= 1_000_000_000L && !batch.isEmpty()) {
            Files.writeString(Path.of("frames-" + PID + ".csv"), batch, StandardOpenOption.CREATE, StandardOpenOption.APPEND);
            batch.setLength(0);
            lastFlush = now;
        }
    }
}
