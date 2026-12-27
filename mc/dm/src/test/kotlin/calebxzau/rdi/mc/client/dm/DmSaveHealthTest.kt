package calebxzau.rdi.mc.client.dm

import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtIo
import java.io.DataInputStream
import java.nio.ByteBuffer
import java.nio.file.Files
import java.util.concurrent.CompletableFuture
import kotlin.test.*

class DmSaveHealthTest {
    private val tracker = DmSaveHealthTracker()
    private val file = SaveKey.File("playerdata/alex.dat")
    private val chunk = SaveKey.Chunk("region/r.0.0.mca", 1)
    private fun final() = tracker.finalResult(CompletableFuture.completedFuture(null), System.nanoTime() + 1_000_000)

    @Test fun memoryOnlyEntitiesAndMixedPoiNeverQualifyForDiskReuse() {
        val entity = DmRegionChunkKey("entities/r.0.0.mca", 1)
        val poi = DmRegionChunkKey("poi/r.0.0.mca", 1)
        val hashes = mapOf(entity to 21L, poi to 42L)
        val memory = DmConfirmedColumns(3L, hashes)
        assertFalse(memory.reusable(entity, 0L))
        assertFalse(memory.reusable(poi, 0L))
        val disk = DmConfirmedColumns(3L, hashes, setOf(entity))
        assertTrue(disk.reusable(entity, 3L))
        assertFalse(disk.reusable(entity, 4L))
        assertFalse(disk.reusable(poi, 0L))
    }

    @Test fun emptyEntityStoreCannotClearFailedWriteAndCreationChecksWithoutStop() {
        val key = SaveKey.Chunk("entities/r.0.0.mca", 1)
        fun saved() = tracker.saveResult(CompletableFuture.completedFuture(null), System.nanoTime() + 1_000_000_000)
        tracker.finish(key, tracker.begin(key), false)
        tracker.entityEmpty(key)
        assertTrue(tracker.knownEmpty(key))
        assertFails { tracker.checked(key, tracker.cutoff()) }
        assertEquals(FinalSaveResult.ChunkSaveFailed, saved())
        tracker.finish(key, tracker.begin(key), true)
        assertFalse(tracker.knownEmpty(key))
        assertEquals(FinalSaveResult.Success, saved())
        assertEquals(FinalSaveResult.ServerLoopCrashed, final())
    }

    @Test fun failedDisconnectBeforeStoppingBlocksFinal() {
        tracker.finish(file, tracker.begin(file), false)
        assertEquals(FinalSaveResult.ServerLoopCrashed, final())
        tracker.stopping = true
        assertEquals(FinalSaveResult.ServerStopFailed, final())
        tracker.stoppedCleanly = true
        assertEquals(FinalSaveResult.PlayerSaveFailed, final())
        tracker.finish(file, tracker.begin(file), true)
        assertEquals(FinalSaveResult.Success, final())
        tracker.stopFailed = true
        assertEquals(FinalSaveResult.ServerStopFailed, final())
    }

    @Test fun olderCompletionCannotHideFailureOrEscapeFinalWait() {
        tracker.stopping = true
        tracker.stoppedCleanly = true
        val old = tracker.begin(chunk)
        tracker.finish(chunk, tracker.begin(chunk), true, serialization = true)
        val other = chunk.copy(slot = 2)
        tracker.finish(other, tracker.begin(other), true)
        assertEquals(FinalSaveResult.IoTimeout, final())
        tracker.finish(chunk, old, true)
        assertFails { tracker.checked(chunk, tracker.cutoff()) }
        assertEquals(FinalSaveResult.SerializationError, final())
        tracker.finish(chunk, tracker.begin(chunk), false)
        assertEquals(FinalSaveResult.ChunkSaveFailed, final())
        tracker.finish(chunk, tracker.begin(chunk), true)
        assertEquals(FinalSaveResult.Success, final())
    }

    @Test fun sameTickRewriteInvalidatesDiskReadButNotFrozenBytes() {
        val data = SaveKey.File("data/maps.dat")
        tracker.finish(data, tracker.begin(data), true)
        val cutoff = tracker.cutoff()
        tracker.checkFiles(cutoff, emptySet())
        val later = tracker.begin(data)
        assertFails { tracker.checkFiles(cutoff, emptySet()) }
        tracker.finish(data, later, true)
        assertFails { tracker.checkFiles(cutoff, emptySet()) }
        tracker.checkFiles(cutoff, setOf(data.path))
    }

    @Test fun detachedBytesRetainLightAndHeightAndIgnoreOnlyTopLevelLongTimes() {
        val buffer = DmNbtBuffer()
        val hash = DmTerrainHash()
        val light = byteArrayOf(3, 4)
        val heights = longArrayOf(9, 8)
        val mod = CompoundTag().apply { putLong("LastUpdate", 4) }
        val tag = CompoundTag().apply {
            putByteArray("BlockLight", light)
            putLongArray("Heightmaps", heights)
            put("mod", mod)
            putLong("LastUpdate", 1)
            putLong("InhabitedTime", 2)
        }
        val bytes = buffer.freeze(tag)
        val first = hash.semantic(bytes)
        tag.putLong("LastUpdate", 777)
        tag.putLong("InhabitedTime", 999)
        assertEquals(first, hash.semantic(buffer.freeze(tag)))
        mod.putLong("LastUpdate", 5)
        assertNotEquals(first, hash.semantic(buffer.freeze(tag)))
        light[0] = 0
        heights[0] = 0
        val frozen = NbtIo.read(DataInputStream(bytes.inputStream()))
        assertEquals(3, frozen.getByteArray("BlockLight")[0].toInt())
        assertEquals(9L, frozen.getLongArray("Heightmaps")[0])
        assertEquals(1L, frozen.getLong("LastUpdate"))
        assertFails { hash.semantic(bytes.copyOf(bytes.size - 1)) }
    }

    @Test fun onlyConfirmedEmptySlotsAllowDeletion() {
        val root = Files.createTempDirectory("dm-slot-")
        try {
            val region = root.resolve("r.0.0.mca")
            fun read() = ChunkReadResult.read(root, 0, 0)
            assertEquals(ChunkReadResult.Absent, read())
            Files.write(region, ByteArray(8192))
            assertEquals(ChunkReadResult.Absent, read())
            val data = ByteBuffer.allocate(12288).putInt(513)
            data.position(8192)
            data.putInt(1).put(0x82.toByte())
            Files.write(region, data.array())
            assertIs<ChunkReadResult.Corrupt>(read())
            assertFails { read().requireReadable() }
            data.putInt(8192, 20).put(8196, 2)
            Files.write(region, data.array().copyOf(8200))
            assertIs<ChunkReadResult.Corrupt>(read())
            Files.write(region, data.array().copyOf(4096))
            assertIs<ChunkReadResult.Corrupt>(read())
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }
}
