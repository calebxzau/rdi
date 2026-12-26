package ipcprobe;

import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.screens.GenericMessageScreen;
import net.minecraft.client.gui.screens.TitleScreen;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.chat.Component;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtAccounter;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.Tag;
import net.minecraft.world.level.storage.LevelStorageSource;
import net.minecraft.client.gui.screens.worldselection.WorldOpenFlows;
import java.util.UUID;
import net.minecraft.world.Difficulty;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.GameRules;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.LevelSettings;
import net.minecraft.world.level.WorldDataConfiguration;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.levelgen.WorldOptions;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.neoforged.api.distmarker.Dist;
import net.neoforged.bus.api.SubscribeEvent;
import net.neoforged.fml.common.EventBusSubscriber;
import net.neoforged.neoforge.client.event.ClientTickEvent;
import net.neoforged.neoforge.event.tick.ServerTickEvent;

// Only loaded from the temporary test mod folder. No production account or world is used.
@EventBusSubscriber(modid="rdi", value=Dist.CLIENT)
public class WorldProbe {
    private static final boolean HOST = "host".equals(System.getProperty("probe.role"));
    private static final boolean TAKEOVER = "takeover".equals(System.getProperty("probe.role"));
    private static final Path RESTORED = TAKEOVER
        ? Path.of("rdi", "dm", "hosting", UUID.fromString(System.getProperty("rdi.probe.host")).toString())
        : null;
    private static final String WORLD = "IPC_Probe";
    private static boolean opened;
    private static volatile boolean saved;
    private static boolean creating;
    private static UUID markedGuest;

    private static void report(String name, String message) {
        try {
            Files.writeString(Path.of(name), message);
        } catch (Exception error) {
            throw new IllegalStateException("Cannot report probe state", error);
        }
        System.out.println("IPC_PROBE " + name + " " + message);
    }

    @SubscribeEvent
    public static void onTick(ClientTickEvent.Post event) throws java.io.IOException {
        var mc = Minecraft.getInstance();
        if (Files.exists(Path.of("do-stop"))) {
            mc.stop();
            return;
        }
        if (mc.level != null && Files.deleteIfExists(Path.of("do-leave"))) {
            mc.level.disconnect();
            mc.disconnect(new GenericMessageScreen(Component.translatable("menu.savingLevel")));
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
                new WorldOpenFlows(mc, LevelStorageSource.createDefault(RESTORED))
                    .openWorld("world", () -> report("failed", "openWorld"));
            }
            return;
        }
        if (!HOST) {
            if (mc.player != null && mc.level != null && !mc.isLocalServer() && !Files.exists(Path.of("joined"))) {
                report("joined", "connected as guest");
            }
            return;
        }
        if (!opened && mc.screen instanceof TitleScreen && mc.getOverlay() == null) {
            opened = true;
            var settings = new LevelSettings(WORLD, GameType.CREATIVE, false, Difficulty.PEACEFUL,
                true, new GameRules(), WorldDataConfiguration.DEFAULT);
            mc.createWorldOpenFlows().createFreshLevel(WORLD, settings,
                new WorldOptions(53531L, false, false), registry -> registry
                    .registryOrThrow(Registries.WORLD_PRESET)
                    .getHolderOrThrow(WorldPresets.FLAT).value().createWorldDimensions(), mc.screen);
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

    @SubscribeEvent
    public static void onServer(ServerTickEvent.Post event) {
        var server = event.getServer();
        if (Files.exists(Path.of("check-alive")) && !Files.exists(Path.of("alive"))) {
            report("alive", Integer.toString(server.getTickCount()));
        }
        if (HOST && saved && "takeover".equals(System.getProperty("probe.case"))
            && !Files.exists(Path.of("guest-marker"))) {
            for (var player : server.getPlayerList().getPlayers()) {
                if ("GuestProbe".equals(player.getGameProfile().getName())) {
                    markedGuest = player.getUUID();
                    player.getInventory().setItem(4, new ItemStack(Items.GOLD_INGOT, 11));
                    player.containerMenu.broadcastChanges();
                    report("guest-marker", "11 gold ingots in slot 4");
                }
            }
        }
        if (markedGuest != null && server.getPlayerList().getPlayer(markedGuest) == null) {
            var path = server.getWorldPath(net.minecraft.world.level.storage.LevelResource.ROOT)
                .resolve("playerdata").resolve(markedGuest + ".dat");
            markedGuest = null;
            try {
                var tag = NbtIo.readCompressed(path, NbtAccounter.create(64L * 1024 * 1024));
                boolean found = false;
                for (var item : tag.getList("Inventory", Tag.TAG_COMPOUND)) {
                    var stacked = (CompoundTag) item;
                    if (stacked.getByte("Slot") == 4 && "minecraft:gold_ingot".equals(stacked.getString("id"))
                        && stacked.getInt("count") == 11) found = true;
                }
                if (!found) throw new IllegalStateException("guest slot 4 was not saved");
                report("guest-saved", "11 gold ingots saved in slot 4");
            } catch (Exception error) {
                report("failed", error.toString());
            }
        }
        if (saved || server.getPlayerList().getPlayers().isEmpty()) return;
        if (TAKEOVER) {
            saved = true;
            try {
                var player = server.getPlayerList().getPlayers().getFirst();
                var marker = server.overworld().getBlockState(new BlockPos(0, -60, 0));
                var dimensions = new java.util.TreeSet<String>();
                for (var level : server.getAllLevels()) dimensions.add(level.dimension().location().toString());
                int diamonds = 0;
                try (var files = Files.list(RESTORED.resolve("world/playerdata"))) {
                    for (var path : files.filter(f -> f.getFileName().toString().endsWith(".dat")).toList()) {
                        if (path.getFileName().toString().equals(player.getUUID() + ".dat")) continue;
                        var nbt = NbtIo.readCompressed(path, NbtAccounter.create(64L * 1024 * 1024));
                        for (var item : nbt.getList("Inventory", Tag.TAG_COMPOUND)) {
                            var stack = (CompoundTag) item;
                            if ("minecraft:diamond".equals(stack.getString("id"))) diamonds += stack.getInt("count");
                        }
                    }
                }
                var ingots = player.getInventory().getItem(4);
                var details = "seed=" + server.overworld().getSeed() + " dimensions=" + dimensions
                    + " storedDiamonds=" + diamonds + " goldBlock=" + marker.is(Blocks.GOLD_BLOCK)
                    + " guestIngots=" + ingots.getCount() + " published=" + server.isPublished();
                if (server.isPublished() || diamonds != 37 || !marker.is(Blocks.GOLD_BLOCK)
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
        saved = true;
        report("saved-marker", "37 diamonds, gold block");
    }
}
