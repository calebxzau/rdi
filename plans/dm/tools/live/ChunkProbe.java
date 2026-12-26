package ipcprobe;

import calebxzau.rdi.mc.client.syncchunk.SyncChunkService;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import net.minecraft.server.level.ServerPlayer;
import net.neoforged.api.distmarker.Dist;
import net.neoforged.bus.api.SubscribeEvent;
import net.neoforged.fml.common.EventBusSubscriber;
import net.neoforged.neoforge.event.tick.ServerTickEvent;

/** Drive the actual server-thread controller, including two rejected operations. */
@EventBusSubscriber(modid="rdi", value=Dist.CLIENT)
public class ChunkProbe {
    private static int phase;
    private static volatile UUID capturing;
    private static final CountDownLatch added = new CountDownLatch(1);
    private static final CountDownLatch removed = new CountDownLatch(1);
    private static final CountDownLatch returned = new CountDownLatch(1);

    public static void duringCapture(UUID gateway) throws InterruptedException {
        if (capturing != null) return;
        capturing = gateway;
        if (!added.await(10, TimeUnit.SECONDS)) {
            WorldProbe.report("failed", "no marker reply during the first capture");
        }
    }

    public static void delayOldReply() throws InterruptedException {
        WorldProbe.report("held-marker", capturing.toString());
        added.countDown();
        if (!removed.await(45, TimeUnit.SECONDS)) {
            WorldProbe.report("failed", "marker was not removed after re-registration");
        }
        returned.countDown();
    }

    private static void race(ServerTickEvent.Post event) {
        var server = event.getServer();
        var chunks = SyncChunkService.INSTANCE;
        var player = server.getPlayerList().getPlayerByName("LocalProbe");
        if (player == null || !chunks.isReady(player) || phase >= 9) return;
        var entries = chunks.entries(server);
        if (phase == 0) {
            if (!entries.isEmpty() || !chunks.add(player)) WorldProbe.report("failed", "marker add rejected");
            phase = 1;
        } else if (phase == 1) {
            // Only a new GET can see the marker while the old ADD result is still blocked.
            if (entries.isEmpty()) return;
            if (entries.size() != 1 || !entries.getFirst().getOwnerId().equals(player.getUUID())
                    || !chunks.remove(player)) WorldProbe.report("failed", "marker reload or removal failed");
            phase = 2;
        } else if (phase == 2) {
            if (!entries.isEmpty()) return;
            removed.countDown();
            phase = 3;
        } else if (returned.getCount() == 0) {
            if (!entries.isEmpty()) WorldProbe.report("failed", "late marker reply changed the new binding");
            if (++phase == 9) WorldProbe.report("late-marker", "empty after replacement and old reply");
        }
    }

    @SubscribeEvent
    public static void tick(ServerTickEvent.Post event) {
        if (capturing != null) {
            race(event);
            return;
        }
        if (!Boolean.getBoolean("probe.chunks") || phase == 2) return;
        var server = event.getServer();
        var chunks = SyncChunkService.INSTANCE;
        ServerPlayer owner = server.getPlayerList().getPlayerByName("LocalProbe");
        ServerPlayer guest = server.getPlayerList().getPlayerByName("GuestProbe");
        if (owner == null || guest == null || !chunks.isReady(owner)) return;
        if (phase == 0) {
            phase = 1;
            guest.teleportTo(owner.getX(), owner.getY(), owner.getZ());
            // Snapshot each player's position when enqueuing the operation.
            boolean submitted = chunks.add(owner) && chunks.add(owner) && chunks.remove(guest);
            guest.teleportTo(owner.getX() + 32, owner.getY(), owner.getZ());
            submitted &= chunks.add(guest) && chunks.remove(owner) && chunks.add(guest);
            if (!submitted) WorldProbe.report("failed", "sync chunk request not queued");
        } else {
            var entries = chunks.entries(server);
            if (entries.size() != 1 || !entries.getFirst().getOwnerId().equals(guest.getUUID())) return;
            phase = 2;
            WorldProbe.report("chunks-complete", "guest owns the final marker after removal");
        }
    }
}
