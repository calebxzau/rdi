package ipcprobe;

import java.nio.file.Path;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.screens.TitleScreen;
import net.minecraft.client.gui.screens.worldselection.WorldOpenFlows;
import net.minecraft.core.registries.Registries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.network.chat.Component;
import net.minecraft.world.level.LevelSettings;
import net.minecraft.world.level.levelgen.WorldOptions;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.minecraft.world.level.storage.LevelStorageSource;
import net.minecraft.client.gui.screens.GenericMessageScreen;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.NbtAccounter;
import net.minecraft.resources.ResourceLocation;
import net.minecraft.world.level.block.Block;
import net.neoforged.api.distmarker.Dist;
import net.neoforged.bus.api.SubscribeEvent;
import net.neoforged.bus.api.EventPriority;
import net.neoforged.neoforge.event.server.ServerStoppingEvent;
import net.neoforged.fml.common.EventBusSubscriber;
import net.neoforged.neoforge.client.event.ClientTickEvent;
import net.neoforged.neoforge.event.tick.ServerTickEvent;
import net.neoforged.neoforge.event.server.ServerStoppedEvent;

@EventBusSubscriber(modid="rdi", value=Dist.CLIENT)
public class ProbePlatform {
    @SubscribeEvent
    public static void onTick(ClientTickEvent.Post event) throws java.io.IOException {
        WorldProbe.onTick();
    }

    @SubscribeEvent(priority = EventPriority.LOWEST)
    public static void delayLocalSave(ServerStoppingEvent event) throws InterruptedException {
        WorldProbe.delayLocalSave(event.getServer());
    }

    @SubscribeEvent
    public static void onStopped(ServerStoppedEvent event) {
        WorldProbe.onStopped(event.getServer());
    }

    @SubscribeEvent
    public static void onServer(ServerTickEvent.Post event) {
        WorldProbe.onServer(event.getServer());
    }

    static void leave(Minecraft mc) {
        mc.disconnect(new GenericMessageScreen(Component.translatable("menu.savingLevel")));
    }

    static void open(Minecraft mc, Path restored) {
        new WorldOpenFlows(mc, LevelStorageSource.createDefault(restored))
            .openWorld("world", () -> WorldProbe.report("failed", "openWorld"));
    }

    static void create(Minecraft mc, String name, LevelSettings settings) {
        mc.createWorldOpenFlows().createFreshLevel(name, settings,
            new WorldOptions(53531L, false, false), registry -> registry
                .registryOrThrow(Registries.WORLD_PRESET)
                .getHolderOrThrow(WorldPresets.FLAT).value().createWorldDimensions(), mc.screen);
    }

    static CompoundTag read(Path path) throws java.io.IOException {
        return NbtIo.readCompressed(path, NbtAccounter.create(64L * 1024 * 1024));
    }

    static int count(CompoundTag item) { return item.getInt("count"); }

    static Block landmark() {
        return BuiltInRegistries.BLOCK.get(ResourceLocation.parse("create:shaft"));
    }
}
