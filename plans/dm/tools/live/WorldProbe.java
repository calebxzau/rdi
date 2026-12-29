package ipcprobe;

import io.netty.channel.ChannelFuture;
import io.netty.util.NetUtil;
import java.lang.ref.WeakReference;
import java.net.InetSocketAddress;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.UUID;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.screens.TitleScreen;
import net.minecraft.client.server.IntegratedServer;
import net.minecraft.client.server.LanServerPinger;
import net.minecraft.core.BlockPos;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.Tag;
import net.minecraft.server.network.ServerConnectionListener;
import net.minecraft.world.Difficulty;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.GameRules;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.LevelSettings;
import net.minecraft.world.level.WorldDataConfiguration;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.ChestBlockEntity;

// Only loaded from the temporary test mod folder. No production account or world is used.
public class WorldProbe {
    private static final boolean HOST = "host".equals(System.getProperty("probe.role"));
    private static final boolean TAKEOVER = "takeover".equals(System.getProperty("probe.role"));
    private static final boolean LIVE_TAKEOVER = "rust-takeover".equals(System.getProperty("probe.case"));
    private static final BlockPos CHEST = new BlockPos(1, -60, 1);
    private static final Path RESTORED = TAKEOVER
        ? Path.of("rdi", "dm", "hosting", UUID.fromString(System.getProperty("rdi.probe.host")).toString())
        : null;
    private static final String WORLD = "IPC_Probe";
    private static boolean opened;
    private static volatile boolean checkingLan = HOST && Boolean.getBoolean("probe.checkLan");
    private static volatile boolean saved;
    private static boolean creating;
    private static UUID markedGuest;
    private static long guestJoinedAt;
    private static boolean guestVerified;
    private static WeakReference<IntegratedServer> checked = new WeakReference<>(null);

    public static boolean checkingLan() {
        return checkingLan;
    }

    private static void verifyPublication(IntegratedServer server, boolean lan) {
        if (!Boolean.getBoolean("probe.verifyPublication") || server == null || !server.isPublished()
                || checked.get() == server) return;
        checked = new WeakReference<>(server);
        try {
            // NoLanBroadcast suppresses real broadcasts, so check the constructor's effect directly.
            var pinger = java.util.Arrays.stream(IntegratedServer.class.getDeclaredFields())
                .filter(field -> field.getType() == LanServerPinger.class).findFirst().orElseThrow();
            pinger.setAccessible(true);
            if ((pinger.get(server) != null) != lan) throw new IllegalStateException("Unexpected LAN pinger");
            if (lan) {
                report("lan-listener", "wildcard requested, pinger created, test isolated");
                return;
            }
            // Check Netty's bound socket, not just the arguments passed to Minecraft.
            var expected = new InetSocketAddress(NetUtil.LOCALHOST4, server.getPort());
            int listeners = 0;
            for (var field : ServerConnectionListener.class.getDeclaredFields()) {
                if (field.getType() != List.class) continue;
                field.setAccessible(true);
                var list = (List<?>) field.get(server.getConnection());
                synchronized (list) {
                    for (var entry : list) {
                        if (entry instanceof ChannelFuture future
                                && future.channel().localAddress() instanceof InetSocketAddress bound) {
                            if (!expected.equals(bound)) throw new IllegalStateException("Unexpected DM bind " + bound);
                            listeners++;
                        }
                    }
                }
            }
            if (listeners != 1) throw new IllegalStateException("Expected one DM listener, got " + listeners);
            report("dm-listener", expected + " pinger absent");
        } catch (ReflectiveOperationException | RuntimeException error) {
            report("failed", error.toString());
        }
    }

    static void report(String name, String message) {
        try {
            Files.writeString(Path.of(name), message);
        } catch (Exception error) {
            throw new IllegalStateException("Cannot report probe state", error);
        }
        System.out.println("IPC_PROBE " + name + " " + message);
    }

    public static void onTick() throws java.io.IOException {
        var mc = Minecraft.getInstance();
        if (!checkingLan) verifyPublication(mc.getSingleplayerServer(), false);
        RecoveryProbe.tick(mc);
        if ("rust-esc".equals(System.getProperty("probe.case")) && !HOST && mc.screen != null
                && mc.screen.getClass().getSimpleName().equals("DmRecoveryScreen")
                && !Files.exists(Path.of("esc"))) {
            var title = mc.screen.getTitle().getString();
            if (!mc.screen.keyPressed(256, 0, 0)) throw new IllegalStateException("ESC was ignored");
            report("esc", title);
        }
        if (Files.deleteIfExists(Path.of("do-close-window"))) {
            org.lwjgl.glfw.GLFW.glfwSetWindowShouldClose(mc.getWindow().getWindow(), true);
            report("closing-window", "requested GLFW window close");
            return;
        }
        if (Files.exists(Path.of("do-stop"))) {
            mc.stop();
            return;
        }
        if (mc.level != null && Files.deleteIfExists(Path.of("do-leave"))) {
            mc.level.disconnect();
            ProbePlatform.leave(mc);
            mc.setScreen(new TitleScreen());
            report("left", "returned to title");
            return;
        }
        if (TAKEOVER) {
            if (!opened && mc.screen instanceof TitleScreen && mc.getOverlay() == null) {
                opened = true;
                if (!Files.isRegularFile(RESTORED.resolve("world/level.dat"))) {
                    report("failed", "missing restored world");
                    return;
                }
                ProbePlatform.open(mc, RESTORED);
            }
            return;
        }
        if (!HOST) {
            IdleProbe.guest(mc);
            if (mc.player != null && mc.level != null && !mc.isLocalServer() && !Files.exists(Path.of("joined"))) {
                report("joined", "connected as guest");
            }
            if (LIVE_TAKEOVER && saved && mc.getSingleplayerServer() != null
                && mc.getSingleplayerServer().isPublished() && !Files.exists(Path.of("takeover-published"))) {
                report("takeover-published", "integrated server ready after takeover");
            }
            return;
        }
        if (checkingLan && mc.getSingleplayerServer() != null && mc.player != null
                && mc.level != null && mc.getOverlay() == null && mc.screen == null) {
            var server = mc.getSingleplayerServer();
            if (server.getPlayerList().getMaxPlayers() != 8
                    || !server.publishServer(null, false, 0) || !server.isPublished()
                    || server.getPlayerList().getMaxPlayers() != 8) {
                report("failed", "unexpected singleplayer or LAN player limit");
                return;
            }
            verifyPublication(server, true);
            report("lan-limit", "8 before and after LAN publication");
            mc.level.disconnect();
            ProbePlatform.leave(mc);
            mc.setScreen(new TitleScreen());
            opened = false;
            checkingLan = false;
            return;
        }
        if (!opened && mc.screen instanceof TitleScreen && mc.getOverlay() == null) {
            opened = true;
            String name = checkingLan ? "LAN_Probe" : WORLD;
            var settings = new LevelSettings(name, GameType.CREATIVE, false, Difficulty.PEACEFUL,
                true, new GameRules(), WorldDataConfiguration.DEFAULT);
            ProbePlatform.create(mc, name, settings);
        }
        if (saved && !creating && mc.level != null && mc.getOverlay() == null && Files.exists(Path.of("do-create"))) {
            creating = true;
            try {
                // Kotlin's Result-returning method has a compiler-mangled JVM name.
                var service = Class.forName("calebxzau.rdi.mc.client.dm.DmHostCreationService");
                var create = java.util.Arrays.stream(service.getDeclaredMethods())
                    .filter(m -> m.getName().startsWith("create-") && m.getParameterCount() == 0)
                    .findFirst().orElseThrow();
                var result = create.invoke(service.getField("INSTANCE").get(null));
                if (result != kotlin.Unit.INSTANCE) throw new IllegalStateException("DM creation failed: " + result);
                report("creating", "started");
            } catch (ReflectiveOperationException | IllegalStateException error) {
                report("failed", error.toString());
            }
        }
        if (mc.getSingleplayerServer() != null && mc.getSingleplayerServer().isPublished() && !Files.exists(Path.of("published"))) {
            report("published", "integrated server ready");
        }
    }

    public static void delayLocalSave(net.minecraft.server.MinecraftServer server) throws InterruptedException {
        if (!HOST || !Boolean.getBoolean("probe.slowSave") || !server.isPublished()) return;
        long started = System.nanoTime();
        report("delaying-local-save", "entered local save");
        Thread.sleep(Boolean.getBoolean("probe.stall") ? 40_000 : 16_000);
        report("local-delay-ms", Long.toString((System.nanoTime() - started) / 1_000_000));
    }

    public static void onStopped(net.minecraft.server.MinecraftServer server) {
        // A host can stop its tick loop before disconnecting the remaining
        // players. Check their saved data after the final local save too.
        if (HOST && LIVE_TAKEOVER && markedGuest != null) {
            verifyGuestSave(server);
        }
    }

    public static void onServer(net.minecraft.server.MinecraftServer server) {
        if (checkingLan) return;
        ChunkProbe.tick(server);
        if (HOST) IdleProbe.host(server);
        if (Files.exists(Path.of("check-alive")) && !Files.exists(Path.of("alive"))) {
            report("alive", Integer.toString(server.getTickCount()));
        }
        if (HOST && saved && (LIVE_TAKEOVER || "takeover".equals(System.getProperty("probe.case")))
            && !Files.exists(Path.of("guest-marker"))) {
            for (var player : server.getPlayerList().getPlayers()) {
                if ("GuestProbe".equals(player.getGameProfile().getName())) {
                    markedGuest = player.getUUID();
                    guestJoinedAt = System.nanoTime();
                    player.getInventory().setItem(4, new ItemStack(Items.GOLD_INGOT, 11));
                    player.containerMenu.broadcastChanges();
                    report("guest-marker", "11 gold ingots in slot 4");
                }
            }
        }
        if (LIVE_TAKEOVER && markedGuest != null && !guestVerified
            && server.getPlayerList().getPlayer(markedGuest) != null) {
            long elapsedMs = (System.nanoTime() - guestJoinedAt) / 1_000_000;
            if (elapsedMs >= 75_000 && (!Boolean.getBoolean("probe.activeDownload")
                    || Files.isRegularFile(Path.of("prefetch-blocked")))) {
                guestVerified = true;
                report("guest-75s", Long.toString(elapsedMs));
            }
        }
        if (markedGuest != null && server.getPlayerList().getPlayer(markedGuest) == null) {
            verifyGuestSave(server);
        }
        verifyWorld(server);
        if (GroupProbe.COUNT > 2) GroupProbe.tick(server, HOST);
    }

    private static void verifyGuestSave(net.minecraft.server.MinecraftServer server) {
        if (LIVE_TAKEOVER && !guestVerified) {
            report("failed", "visitor disconnected before 75 seconds");
            markedGuest = null;
            return;
        }
        var path = server.getWorldPath(net.minecraft.world.level.storage.LevelResource.ROOT)
            .resolve("playerdata").resolve(markedGuest + ".dat");
        markedGuest = null;
        try {
            var tag = ProbePlatform.read(path);
            boolean found = false;
            for (var item : tag.getList("Inventory", Tag.TAG_COMPOUND)) {
                var stacked = (CompoundTag) item;
                if (stacked.getByte("Slot") == 4 && "minecraft:gold_ingot".equals(stacked.getString("id"))
                    && ProbePlatform.count(stacked) == 11) found = true;
            }
            if (!found) throw new IllegalStateException("guest slot 4 was not saved");
            report("guest-saved", "11 gold ingots saved in slot 4");
        } catch (Exception error) {
            report("failed", error.toString());
        }
    }

    private static void verifyWorld(net.minecraft.server.MinecraftServer server) {
        if (saved || server.getPlayerList().getPlayers().isEmpty()) return;
        if (TAKEOVER || (LIVE_TAKEOVER && !HOST)) {
            saved = true;
            try {
                var player = server.getPlayerList().getPlayers().getFirst();
                var marker = server.overworld().getBlockState(new BlockPos(0, -60, 0));
                var dimensions = new java.util.TreeSet<String>();
                for (var level : server.getAllLevels()) dimensions.add(level.dimension().location().toString());
                int diamonds = 0;
                Path world = server.getWorldPath(net.minecraft.world.level.storage.LevelResource.ROOT);
                try (var files = Files.list(world.resolve("playerdata"))) {
                    for (var path : files.filter(f -> f.getFileName().toString().endsWith(".dat")).toList()) {
                        if (path.getFileName().toString().equals(player.getUUID() + ".dat")) continue;
                        var nbt = ProbePlatform.read(path);
                        for (var item : nbt.getList("Inventory", Tag.TAG_COMPOUND)) {
                            var stack = (CompoundTag) item;
                            if ("minecraft:diamond".equals(stack.getString("id"))) diamonds += ProbePlatform.count(stack);
                        }
                    }
                }
                var ingots = player.getInventory().getItem(4);
                var details = "seed=" + server.overworld().getSeed() + " dimensions=" + dimensions
                    + " storedDiamonds=" + diamonds + " goldBlock=" + marker.is(Blocks.GOLD_BLOCK)
                    + " guestIngots=" + ingots.getCount() + " published=" + server.isPublished();
                if (LIVE_TAKEOVER) {
                    if (!(server.overworld().getBlockEntity(CHEST) instanceof ChestBlockEntity chest)
                            || !chest.getItem(7).is(Items.EMERALD) || chest.getItem(7).getCount() != 19) {
                        throw new IllegalStateException("missing chest contents after takeover");
                    }
                    details += " chestEmeralds=19";
                }
                if ((TAKEOVER && server.isPublished()) || diamonds != 37 || !marker.is(Blocks.GOLD_BLOCK)
                    || !ingots.is(Items.GOLD_INGOT) || ingots.getCount() != 11
                    || server.overworld().getSeed() != 53531L || !dimensions.containsAll(java.util.List.of(
                        "minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"))
                    || net.minecraft.world.level.chunk.storage.RegionFileVersion.fromId(8) == null) {
                    report("failed", details);
                    return;
                }
                report("saved-marker", details);
            } catch (Exception error) {
                report("failed", error.toString());
            }
            return;
        }
        if (!HOST) return;
        var player = server.getPlayerList().getPlayers().getFirst();
        player.getInventory().setItem(3, new ItemStack(Items.DIAMOND, 37));
        server.overworld().setBlockAndUpdate(new BlockPos(0, -60, 0), Blocks.GOLD_BLOCK.defaultBlockState());
        if (LIVE_TAKEOVER) {
            server.overworld().setBlockAndUpdate(CHEST, Blocks.CHEST.defaultBlockState());
            if (!(server.overworld().getBlockEntity(CHEST) instanceof ChestBlockEntity chest)) {
                report("failed", "could not create fixture chest");
                return;
            }
            chest.setItem(7, new ItemStack(Items.EMERALD, 19));
            chest.setChanged();
        }
        saved = true;
        report("saved-marker", "37 diamonds, gold block");
    }
}
