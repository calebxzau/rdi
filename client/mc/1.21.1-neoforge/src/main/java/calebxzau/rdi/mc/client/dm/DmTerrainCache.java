package calebxzau.rdi.mc.client.dm;

import calebxzau.rdi.mc.client.mixin.AccessorDmChunkSerializer;
import calebxzau.rdi.mc.syncchunk.SyncChunkKey;
import com.mojang.serialization.Codec;
import com.mojang.serialization.DynamicOps;
import net.minecraft.core.Holder;
import net.minecraft.core.Registry;
import net.minecraft.core.registries.Registries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.BitStorage;
import net.minecraft.util.SimpleBitStorage;
import net.minecraft.util.ZeroBitStorage;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.HashMapPalette;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.LinearPalette;
import net.minecraft.world.level.chunk.Palette;
import net.minecraft.world.level.chunk.PalettedContainer;
import net.minecraft.world.level.chunk.PalettedContainerRO;
import net.minecraft.world.level.chunk.SingleValuePalette;
import net.minecraft.world.level.chunk.storage.ChunkSerializer;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.lang.ref.WeakReference;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.Set;
import java.util.WeakHashMap;

/** One DM binding, server thread only. No live chunks escape to the checkpoint worker. */
public final class DmTerrainCache implements DmTerrainCacheAccess {
    private static final Logger LOGGER = LoggerFactory.getLogger(DmTerrainCache.class);
    private static final ThreadLocal<Lookup> ACTIVE = new ThreadLocal<>();
    private static final int BLOCKS = 4096;
    private static final int BIOMES = 64;
    private final LinkedHashMap<SyncChunkKey, Column> columns = new LinkedHashMap<>(32, 0.75f, true);
    private final long limit;
    private final ByteArrayOutputStream buffer = new ByteArrayOutputStream();
    private final DataOutputStream output = new DataOutputStream(buffer);
    private long weight;
    private Registry<Biome> registry;
    private Codec<PalettedContainerRO<Holder<Biome>>> biomeCodec;
    private boolean warned;
    private int hits;

    public DmTerrainCache() {
        this(64L << 20);
    }

    DmTerrainCache(long limit) {
        this.limit = limit;
    }

    public long bytes() { return weight; }
    public int hits() { return hits; }

    /** Static scope lasts only for the synchronous serializer call, ending before ChunkDataEvent.Save. */
    private record Lookup(DmTerrainCache cache, LevelChunk chunk, Column column) {}

    static final class Column {
        final WeakReference<LevelChunk> chunk;
        // Exact vanilla containers use identity equality. Never keep a detached section alive.
        final WeakHashMap<PalettedContainer<?>, Entry> entries = new WeakHashMap<>();
        long bytes = 512;

        Column(LevelChunk chunk) {
            this.chunk = new WeakReference<>(chunk);
        }
    }

    /** Every input to vanilla pack(), including palette order and unused slots. */
    static final class Inputs {
        final int size;
        final int bits;
        final long[] raw;
        final Object[] values;

        Inputs(Palette<?> palette, BitStorage storage) {
            this.size = storage.getSize();
            this.bits = storage.getBits();
            this.raw = storage.getRaw().clone();
            this.values = new Object[palette.getSize()];
            for (int i = 0; i < values.length; i++) values[i] = palette.valueFor(i);
        }

        boolean matches(Palette<?> palette, BitStorage storage) {
            if (size != storage.getSize() || bits != storage.getBits() || values.length != palette.getSize()
                || !Arrays.equals(raw, storage.getRaw())) return false;
            for (int i = 0; i < values.length; i++) {
                if (values[i] != palette.valueFor(i)) return false;
            }
            return true;
        }
    }

    private record Entry(Inputs inputs, byte[] encoded) {
        // Charge array payloads, 8-byte references and an allowance for index and object overhead.
        long bytes() {
            return 256L + encoded.length + 8L * (inputs.raw.length + inputs.values.length);
        }
    }

    public void clear() {
        columns.clear();
        weight = 0;
        registry = null;
        biomeCodec = null;
    }

    public void retain(Set<SyncChunkKey> keep) {
        var iterator = columns.entrySet().iterator();
        while (iterator.hasNext()) {
            var entry = iterator.next();
            if (!keep.contains(entry.getKey()) || entry.getValue().chunk.get() == null) {
                weight -= entry.getValue().bytes;
                iterator.remove();
            }
        }
    }

    @Override
    public void evict(SyncChunkKey key) {
        remove(key);
    }

    Column remove(SyncChunkKey key) {
        Column old = columns.remove(key);
        if (old != null) weight -= old.bytes;
        return old;
    }

    void store(SyncChunkKey key, Column column) {
        remove(key);
        if (column.bytes > limit) return;
        while (weight + column.bytes > limit) weight -= columns.pollFirstEntry().getValue().bytes;
        columns.put(key, column);
        weight += column.bytes;
    }

    private static boolean supported(PalettedContainer.Data<?> data, int size) {
        Class<?> palette = data.palette().getClass();
        Class<?> storage = data.storage().getClass();
        return data.storage().getSize() == size
            && (storage == SimpleBitStorage.class || storage == ZeroBitStorage.class)
            && (palette == SingleValuePalette.class || palette == LinearPalette.class || palette == HashMapPalette.class);
    }

    public void prepare(ServerLevel level, SyncChunkKey key) {
        Column previous = remove(key);
        try {
            LevelChunk chunk = level.getChunkSource().getChunkNow(key.getChunkX(), key.getChunkZ());
            if (chunk == null || chunk.getLevel() != level) return;
            Registry<Biome> current = level.registryAccess().registryOrThrow(Registries.BIOME);
            if (registry != current) {
                clear();
                biomeCodec = AccessorDmChunkSerializer.rdi$biomeCodec(current);
                registry = current;
                previous = null;
            }
            if (previous != null && previous.chunk.get() != chunk) previous = null;
            Column column = new Column(chunk);
            for (var section : chunk.getSections()) {
                prepare(column, previous, section.getStates(), AccessorDmChunkSerializer.rdi$blockCodec(), BLOCKS);
                prepare(column, previous, section.getBiomes(), biomeCodec, BIOMES);
                if (column.bytes > limit) return;
            }
            if (!column.entries.isEmpty()) store(key, column);
        } catch (Exception failure) {
            // Speculative failure drops the whole column. The real save still runs and propagates errors.
            if (!warned) {
                warned = true;
                LOGGER.warn("DM terrain preparation failed for {}, using the live serializer", key, failure);
            }
        }
    }

    private <T> void prepare(Column column, Column previous, T value, Codec<T> codec, int size) throws IOException {
        if (value.getClass() != PalettedContainer.class) return;
        var container = (PalettedContainer<?>) value;
        var data = container.data;
        if (!supported(data, size)) return;
        Entry entry = previous == null ? null : previous.entries.get(container);
        if (entry == null || !entry.inputs.matches(data.palette(), data.storage())) {
            Inputs inputs = new Inputs(data.palette(), data.storage());
            for (Object item : inputs.values) {
                if (item == null || item.getClass() != (size == BLOCKS ? BlockState.class : Holder.Reference.class)) return;
            }
            if (!(codec.encodeStart(NbtOps.INSTANCE, value).getOrThrow() instanceof CompoundTag tag)) return;
            // Do not associate bytes with state changed by a codec or another mod during preparation.
            if (data != container.data || !inputs.matches(data.palette(), data.storage())) return;
            buffer.reset();
            NbtIo.writeUnnamedTag(tag, output);
            if (buffer.size() > 1 << 20) return;
            entry = new Entry(inputs, buffer.toByteArray());
        }
        column.entries.put(container, entry);
        column.bytes += entry.bytes();
    }

    public void beginCapture(Set<SyncChunkKey> keep) {
        retain(keep);
        hits = 0;
    }

    public CompoundTag serialize(ServerLevel level, LevelChunk chunk) {
        var pos = chunk.getPos();
        Column column = columns.get(new SyncChunkKey(level.dimension().location().toString(), pos.x, pos.z));
        if (column == null || column.chunk.get() != chunk || registry != level.registryAccess().registryOrThrow(Registries.BIOME)) {
            return ChunkSerializer.write(level, chunk);
        }
        ACTIVE.set(new Lookup(this, chunk, column));
        try {
            return ChunkSerializer.write(level, chunk);
        } finally {
            ACTIVE.remove();
        }
    }

    public static Codec<PalettedContainerRO<Holder<Biome>>> biomeCodec(ChunkAccess chunk, Registry<Biome> registry) {
        Lookup lookup = ACTIVE.get();
        return lookup != null && lookup.chunk == chunk && lookup.cache.registry == registry ? lookup.cache.biomeCodec : null;
    }

    /** Called at the exact encodeStart site, including when a section was replaced after preparation. */
    public static CompoundTag lookup(ChunkAccess chunk, Codec<?> codec, DynamicOps<?> ops, Object value) {
        Lookup lookup = ACTIVE.get();
        if (lookup == null || lookup.chunk != chunk || ops != NbtOps.INSTANCE
            || !(value instanceof PalettedContainer<?> container) || value.getClass() != PalettedContainer.class) return null;
        Entry entry = lookup.column.entries.get(container);
        if (entry == null) return null;
        Inputs inputs = entry.inputs;
        Codec<?> expected = inputs.size == BLOCKS ? AccessorDmChunkSerializer.rdi$blockCodec() : lookup.cache.biomeCodec;
        if (codec != expected) return null;
        var data = container.data;
        if (!supported(data, inputs.size) || !inputs.matches(data.palette(), data.storage())) return null;
        lookup.cache.hits++;
        return new DmPaletteTag(entry.encoded);
    }
}
