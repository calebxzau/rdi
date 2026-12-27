package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import net.minecraft.core.IdMapper
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.ListTag
import net.minecraft.nbt.NbtAccounter
import net.minecraft.nbt.NbtIo
import net.minecraft.nbt.Tag
import net.minecraft.util.SimpleBitStorage
import net.minecraft.util.ZeroBitStorage
import net.minecraft.world.level.chunk.PalettedContainer
import java.io.DataInputStream
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DmTerrainCacheTest {
    private val nbt = DmNbtBuffer()
    private val keys = (1..64).mapTo(linkedSetOf()) { SyncChunkKey("minecraft:overworld", it, -5) }

    private fun paletteTag() = CompoundTag().apply {
        put("palette", ListTag().apply {
            add(CompoundTag().apply { putString("Name", "minecraft:stone") })
        })
        putLongArray("data", longArrayOf(123, 456))
    }

    private fun decode(bytes: ByteArray) = NbtIo.read(DataInputStream(bytes.inputStream()), NbtAccounter.unlimitedHeap())

    @Test
    fun untouchedViewWritesOnlyTheChildPayloadAndSurvivesReads() {
        val plain = paletteTag()
        val cached = DmPaletteTag(nbt.freeze(plain))
        val expected = nbt.freeze(CompoundTag().apply { put("block_states", plain) })
        val parent = CompoundTag().apply { put("block_states", cached) }
        assertContentEquals(expected, nbt.freeze(parent))
        assertEquals(plain, cached)
        assertEquals(plain, cached.copy())
        assertContentEquals(expected, nbt.freeze(parent))
    }

    @Test
    fun eventChangesToListsArraysKeysAndNestedTagsArePrivateToOneSave() {
        val encoded = nbt.freeze(paletteTag())
        val first = DmPaletteTag(encoded)
        val second = DmPaletteTag(encoded)
        first.getLongArray("data")[1] = -88
        first.getList("palette", Tag.TAG_COMPOUND.toInt()).getCompound(0).putString("Name", "mod:变更\u0000🔥")
        val edited = decode(nbt.freeze(first))
        assertEquals(-88L, edited.getLongArray("data")[1])
        assertEquals("mod:变更\u0000🔥", edited.getList("palette", Tag.TAG_COMPOUND.toInt()).getCompound(0).getString("Name"))
        first.getList("palette", Tag.TAG_COMPOUND.toInt()).clear()
        first.allKeys.remove("data")
        first.putInt("extra", 42)
        val changed = decode(nbt.freeze(first))
        assertFalse(changed.contains("data"))
        assertTrue(changed.getList("palette", Tag.TAG_COMPOUND.toInt()).isEmpty())
        assertEquals(42, changed.getInt("extra"))
        assertContentEquals(nbt.freeze(paletteTag()), nbt.freeze(second))
        assertEquals(paletteTag(), second)
    }

    @Test
    fun exactValidationIncludesInPlaceBitChangesOrderAndReferenceIdentity() {
        val a = String(charArrayOf('a'))
        val b = "b"
        fun palette(vararg entries: String) = PalettedContainer(
            IdMapper<String>(), entries.first(), PalettedContainer.Strategy.SECTION_STATES,
        ).apply {
            entries.forEachIndexed { index, value -> set(index, 0, 0, value) }
        }.data.palette()
        val palette = palette(a, b)
        val bits = SimpleBitStorage(4, 4096)
        val entry = DmTerrainCache.Inputs(palette, bits)
        assertTrue(entry.matches(palette, bits))
        bits.raw[bits.raw.lastIndex] = 1L
        assertFalse(entry.matches(palette, bits))
        bits.raw[bits.raw.lastIndex] = 0L
        assertTrue(entry.matches(palette, bits))
        assertFalse(entry.matches(palette(b, a), bits))
        assertFalse(entry.matches(palette(String(charArrayOf('a')), b), bits))
        assertFalse(entry.matches(palette(a), bits))
        assertFalse(entry.matches(palette, SimpleBitStorage(5, 4096)))
        val single = DmTerrainCache.Inputs(palette(a), ZeroBitStorage(64))
        assertFalse(single.matches(palette(a), ZeroBitStorage(4096)))
        assertFalse(single.matches(palette(b), ZeroBitStorage(64)))
    }

    @Test
    fun chargedBytesAreBoundedAcrossDimensionsReplacementAndInvalidation() {
        val key = keys.first()
        val nether = key.copy(dimensionId = "minecraft:the_nether")
        val cache = DmTerrainCache(1024)
        fun column() = DmTerrainCache.Column(null)
        cache.store(key, column())
        cache.store(nether, column())
        assertEquals(1024L, cache.bytes())
        cache.store(key, column())
        cache.store(keys.last(), column())
        assertNull(cache.remove(nether))
        assertNotNull(cache.remove(key))
        assertEquals(512L, cache.bytes())
        cache.store(key, column().apply { bytes = 1025 })
        assertNull(cache.remove(key))
        cache.beginCapture(emptySet())
        assertEquals(0L, cache.bytes())
        cache.store(nether, column())
        cache.clear()
        assertEquals(0L, cache.bytes())
        assertNull(cache.remove(nether))
    }

    @Test
    fun initialWaitIsBoundedAndRetriesCannotRestartIt() {
        val prep = DmTerrainPreparation(DmTerrainCache()) { 0L }
        val end = 10L + DmTerrainPreparation.WINDOW_NANOS
        assertFalse(prep.inWindow(5, 10))
        assertTrue(prep.needsScope(10, 10))
        prep.start(10, 10, keys)
        var calls = 0
        assertFalse(prep.ready(10, 10) { calls++ })
        assertEquals(16, calls)
        assertFalse(prep.needsScope(20, 10))
        assertTrue(prep.ready(end, 10) { error("expired") })
        prep.finish()
        assertFalse(prep.needsScope(end + 1, end + 1))
        assertTrue(prep.ready(end + 1, end + 1) { error("late") })
    }

    @Test
    fun initialCompletionCanBeEarlyAndPeriodicPreparationNeverDelaysCapture() {
        var clock = 0L
        val prep = DmTerrainPreparation(DmTerrainCache()) { clock }
        prep.start(0, 0, setOf(keys.first()))
        assertFalse(prep.ready(0, 0) { clock += 2_000_000 })
        assertTrue(prep.ready(50_000_000, 0) { error("finished") })
        prep.finish()
        val due = 60_000_000_000L
        val start = due - DmTerrainPreparation.WINDOW_NANOS
        assertFalse(prep.inWindow(start - 1, due))
        assertTrue(prep.needsScope(start, due))
        prep.start(start, due, keys)
        var calls = 0
        assertFalse(prep.ready(start, due) { clock += 800_000; calls++ })
        assertEquals(2, calls)
        assertTrue(prep.ready(due, due) { error("deadline") })
        prep.finish()
        prep.start(start, due, emptySet())
        assertFalse(prep.ready(start, due) { error("empty") })
        assertTrue(prep.ready(due, due) { error("empty") })
    }
}
