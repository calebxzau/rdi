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
import net.minecraft.client.gui.screens.GenericDirtMessageScreen;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;

final class ProbePlatform {
    static void leave(Minecraft mc) {
        mc.clearLevel(new GenericDirtMessageScreen(Component.translatable("menu.savingLevel")));
    }

    static void open(Minecraft mc, Path restored) {
        new WorldOpenFlows(mc, LevelStorageSource.createDefault(restored)).loadLevel(new TitleScreen(), "world");
    }

    static void create(Minecraft mc, String name, LevelSettings settings) {
        mc.createWorldOpenFlows().createFreshLevel(name, settings,
            new WorldOptions(53531L, false, false), registry -> registry
                .registryOrThrow(Registries.WORLD_PRESET)
                .getHolderOrThrow(WorldPresets.FLAT).value().createWorldDimensions());
    }

    static CompoundTag read(Path path) throws java.io.IOException {
        return NbtIo.readCompressed(path.toFile());
    }

    static int count(CompoundTag item) { return item.getByte("Count"); }

    static Block landmark() { return Blocks.LAPIS_BLOCK; }
}
