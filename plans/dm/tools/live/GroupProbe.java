package ipcprobe;

import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.HashMap;
import java.util.Map;
import java.util.UUID;
import java.util.stream.Collectors;
import calebxzau.rdi.mc.client.dm.DmWorldCheckpointService;
import net.minecraft.core.BlockPos;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.Tag;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.storage.LevelResource;

final class GroupProbe {
    static final int COUNT = Integer.getInteger("probe.count", 0);
    private static final BlockPos SHAFT = new BlockPos(1, -60, 0);
    private static final BlockPos BASE = new BlockPos(512, -60, 0);
    private static final Path PAYLOAD = Path.of("..", "large.bin");
    private static final Map<UUID, Long> visits = new HashMap<>();
    private static final Map<UUID, Integer> inventory = new HashMap<>();
    private static MinecraftServer current;
    private static int round;
    private static boolean verified;
    private static boolean carrying;

    static void tick(MinecraftServer server, boolean initial) {
        try {
            var players = server.getPlayerList().getPlayers();
            if (players.isEmpty()) return;
            if (current != server) {
                current = server;
                round = 0;
                visits.clear();
                verified = false;
            }
            if (!verified) {
                verify(server, players.getFirst(), initial);
                verified = true;
            }
            if (!server.isPublished()) return;
            var command = Path.of("round");
            if (Files.exists(command)) {
                round = Integer.parseInt(Files.readString(command));
                Files.delete(command);
                visits.clear();
                if (round == 1 && COUNT == 3) {
                    if (Files.exists(PAYLOAD)) {
                        var data = server.getWorldPath(LevelResource.ROOT).resolve("data");
                        Files.copy(PAYLOAD, data.resolve("large.bin"));
                    }
                    players.getFirst().containerMenu.setCarried(new ItemStack(Items.STICK));
                    carrying = true;
                }
            }
            if (carrying) {
                var status = DmWorldCheckpointService.INSTANCE.status();
                if (status.contains("等待玩家清空临时槽位")) {
                    players.getFirst().containerMenu.setCarried(ItemStack.EMPTY);
                    carrying = false;
                    WorldProbe.report("slot-cleared", status);
                }
            }
            if (round == 0 || Files.exists(Path.of("visitors-" + round))) return;
            visits.keySet().removeIf(id -> server.getPlayerList().getPlayer(id) == null);
            var first = players.getFirst();
            long now = System.nanoTime();
            for (var player : players) {
                if (player == first || visits.containsKey(player.getUUID())) continue;
                int count = amount(player);
                player.getInventory().setItem(4, new ItemStack(Items.GOLD_INGOT, count));
                player.containerMenu.broadcastChanges();
                visits.put(player.getUUID(), now);
            }
            if (carrying || visits.size() != COUNT - 1 ||
                    visits.values().stream().anyMatch(t -> now - t <= 75_000_000_000L)) return;
            if (COUNT == 9 && "rust-pressure".equals(System.getProperty("probe.case"))) {
                var list = server.getPlayerList();
                var profile = new com.mojang.authlib.GameProfile(
                    UUID.fromString("01900000-0000-7000-8000-000000000010"), "ExtraProbe");
                var refusal = list.canPlayerLogin(new java.net.InetSocketAddress("127.0.0.1", 1), profile);
                if (list.getMaxPlayers() != 9 || refusal == null
                        || !refusal.equals(net.minecraft.network.chat.Component.translatable("multiplayer.disconnect.server_full"))) {
                    throw new IllegalStateException("unexpected tenth player result " + refusal);
                }
                WorldProbe.report("player-limit", "9 connected, extra login check returned server_full");
            }
            var data = visits.entrySet().stream().map(e ->
                "[\"" + e.getKey() + "\"," + (now - e.getValue()) / 1_000_000L + "]"
            ).collect(Collectors.joining(",", "[", "]"));
            WorldProbe.report("visitors-" + round, data);
        } catch (Exception error) {
            WorldProbe.report("failed", error.toString());
        }
    }

    private static int amount(ServerPlayer player) {
        var name = player.getGameProfile().getName();
        if (name.equals("LocalProbe")) return 10;
        if (name.equals("GuestProbe")) return 11;
        return 10 + Integer.parseInt(name.substring("GuestProbe".length()));
    }

    private static void verify(MinecraftServer server, ServerPlayer player, boolean initial) throws Exception {
        var world = server.overworld();
        var shaft = ProbePlatform.landmark();
        if (shaft == Blocks.AIR) throw new IllegalStateException("missing test landmark");
        if (initial) {
            if (Files.exists(PAYLOAD)) {
                var data = server.getWorldPath(LevelResource.ROOT).resolve("data");
                var source = Path.of("..", "p0.bin");
                var installed = data.resolve("p0.bin");
                // The original host opens the singleplayer world and then the installed DM copy.
                if (Files.exists(Path.of("fixture"))) {
                    if (Files.mismatch(source, installed) != -1) {
                        throw new IllegalStateException("initial DM payload changed during installation");
                    }
                } else {
                    Files.createDirectories(data);
                    Files.copy(source, installed);
                }
            }
            world.setBlockAndUpdate(SHAFT, shaft.defaultBlockState());
            world.setBlockAndUpdate(BASE, Blocks.EMERALD_BLOCK.defaultBlockState());
            player.getInventory().setItem(4, new ItemStack(Items.GOLD_INGOT, amount(player)));
            player.teleportTo(0.5, -59, 0.5);
            WorldProbe.report("fixture", shaft + ", gold block, unmarked distant emerald block");
            return;
        }
        var dimensions = new java.util.TreeSet<String>();
        for (var level : server.getAllLevels()) dimensions.add(level.dimension().location().toString());
        var inv = player.getInventory().getItem(4);
        if (world.getSeed() != 53531L || !world.getBlockState(SHAFT).is(shaft)
                || !world.getBlockState(new BlockPos(0, -60, 0)).is(Blocks.GOLD_BLOCK)
                || !dimensions.containsAll(java.util.List.of("minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"))
                || !inv.is(Items.GOLD_INGOT) || inv.getCount() != amount(player)) {
            throw new IllegalStateException("invalid restored seed, blocks, dimensions or inventory");
        }
        var path = server.getWorldPath(LevelResource.ROOT).resolve("playerdata");
        inventory.clear();
        inventory.put(player.getUUID(), inv.getCount());
        int diamonds = player.getInventory().getItem(3).is(Items.DIAMOND) ? player.getInventory().getItem(3).getCount() : 0;
        try (var files = Files.list(path)) {
            for (var file : files.filter(p -> p.getFileName().toString().endsWith(".dat")).toList()) {
                var id = UUID.fromString(file.getFileName().toString().replace(".dat", ""));
                if (id.equals(player.getUUID())) continue;
                var data = ProbePlatform.read(file);
                for (var item : data.getList("Inventory", Tag.TAG_COMPOUND)) {
                    var stack = (CompoundTag) item;
                    if (stack.getByte("Slot") == 4 && stack.getString("id").equals("minecraft:gold_ingot")) {
                        inventory.put(id, ProbePlatform.count(stack));
                    }
                    if (stack.getByte("Slot") == 3 && stack.getString("id").equals("minecraft:diamond")) {
                        diamonds += ProbePlatform.count(stack);
                    }
                }
            }
        }
        var expected = new HashMap<UUID, Integer>();
        for (String line : Files.readAllLines(Path.of("..", "expected-players"))) {
            var pair = line.split(" ");
            expected.put(UUID.fromString(pair[0]), Integer.parseInt(pair[1]));
        }
        if (diamonds != 37 || !inventory.equals(expected)) throw new IllegalStateException("wrong player inventory " + inventory);
        var extra = "";
        if (Files.exists(PAYLOAD)) {
            var data = server.getWorldPath(LevelResource.ROOT).resolve("data");
            if (Files.mismatch(Path.of("..", "p0.bin"), data.resolve("p0.bin")) != -1
                    || Files.mismatch(PAYLOAD, data.resolve("large.bin")) != -1) {
                throw new IllegalStateException("synthetic payload changed");
            }
            var digest = MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(data.resolve("large.bin")));
            extra = " largeSha256=" + java.util.HexFormat.of().formatHex(digest);
        }
        WorldProbe.report("verified", "seed=53531 dimensions=" + dimensions + " diamonds=" + diamonds
                + " inventories=" + inventory + " shaft=true gold=true distantBase="
                + world.getBlockState(BASE).is(Blocks.EMERALD_BLOCK) + extra);
    }
}
