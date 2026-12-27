package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFails

class DmFinalSaveScopeTest {
    private val tracker = DmSaveHealthTracker().apply {
        stopping = true
        stoppedCleanly = true
    }
    private val kept = SyncChunkKey("minecraft:overworld", 5, 6)
    private val player = SyncChunkKey("mod:a/b", -32, 0)
    private val keep = DmCheckpointKeepSet.build(listOf(kept), listOf(player))
    private val outside = SaveKey.Chunk("region/r.0.0.mca", 0)
    private val tasks = CompletableFuture.completedFuture<Void>(null)
    private fun deadline() = System.nanoTime() + TimeUnit.SECONDS.toNanos(1)
    private fun final() = tracker.finalResult(tasks, deadline(), keep)
    private fun failSerialization(key: SaveKey) = tracker.finish(key, tracker.begin(key), true, serialization = true)

    @Test
    fun captureWaitsForExistingWorkersAndStillReportsTheirFailures() {
        val first = tracker.begin(outside)
        val writes = tracker.pendingWrites()
        val laterKey = SaveKey.File("playerdata/late.dat")
        val later = tracker.begin(laterKey)
        assertEquals(false, writes.isDone)
        tracker.finish(outside, first, false)
        assertEquals(true, writes.isDone)
        assertEquals(false, tracker.pendingWrites().isDone)
        tracker.finish(laterKey, later, true)
        assertEquals(FinalSaveResult.ChunkSaveFailed, tracker.saveResult(writes, deadline()))
    }

    @Test
    fun onlyFinalSaveMayIgnoreSerializationOutsideFrozenKeep() {
        val distant = player.copy(chunkX = -34)
        DmCheckpointKeepSet.slotsOf(distant).forEach { (region, slot) ->
            failSerialization(SaveKey.Chunk(region, slot))
        }
        failSerialization(outside)
        assertEquals(FinalSaveResult.Success, final())
        assertEquals(FinalSaveResult.SerializationError, tracker.saveResult(tasks, deadline()))
        assertEquals(FinalSaveResult.SerializationError, tracker.finalResult(tasks, deadline()))
        assertFails { tracker.checked(outside, tracker.cutoff()) }
    }

    @Test
    fun selectedAndOfflinePlayerNeighborhoodFailuresStillBlock() {
        failSerialization(outside)
        for (chunk in listOf(kept, player.copy(chunkX = -33, chunkZ = -1))) {
            for ((region, slot) in DmCheckpointKeepSet.slotsOf(chunk)) {
                val key = SaveKey.Chunk(region, slot)
                failSerialization(key)
                assertEquals(FinalSaveResult.SerializationError, final())
                tracker.finish(key, tracker.begin(key), true)
            }
        }
        assertEquals(FinalSaveResult.Success, final())
    }

    @Test
    fun unknownAddressesAndGlobalFilesCannotBeExcluded() {
        failSerialization(outside)
        for (path in listOf("data/maps/r.0.0.mca", "region/r.01.0.mca", "region/r.2147483647.0.mca",
            "dimensions/mod/a/../region/r.0.0.mca", "dimensions/minecraft/overworld/region/r.0.0.mca")) {
            val key = SaveKey.Chunk(path, 0)
            failSerialization(key)
            assertEquals(FinalSaveResult.SerializationError, final(), path)
            tracker.finish(key, tracker.begin(key), true)
        }
        failSerialization(SaveKey.File("level.dat"))
        assertEquals(FinalSaveResult.SerializationError, final())
    }

    @Test
    fun pendingAndFailedWritesOutsideKeepStillBlockFinal() {
        val older = tracker.begin(outside)
        failSerialization(outside)
        assertEquals(FinalSaveResult.IoTimeout, tracker.finalResult(tasks, System.nanoTime(), keep))
        tracker.finish(outside, older, false)
        assertEquals(FinalSaveResult.ChunkSaveFailed, final())
        tracker.finish(outside, tracker.begin(outside), true)
        assertEquals(FinalSaveResult.Success, final())
        tracker.finish(outside, tracker.begin(outside), false)
        assertEquals(FinalSaveResult.ChunkSaveFailed, final())
        val failedTasks = CompletableFuture.failedFuture<Void>(IllegalStateException("I/O"))
        assertEquals(FinalSaveResult.WorldDataSaveFailed, tracker.finalResult(failedTasks, deadline(), keep))
    }

    @Test
    fun serializationCannotHideAnEarlierFailedWrite() {
        tracker.finish(outside, tracker.begin(outside), false)
        failSerialization(outside)
        assertEquals(FinalSaveResult.ChunkSaveFailed, final())
        tracker.finish(outside, tracker.begin(outside), true)
        failSerialization(outside)
        assertEquals(FinalSaveResult.Success, final())
    }

    @Test
    fun onlyASuccessfulWriteNewerThanTheIoFailureCanClearIt() {
        val older = tracker.begin(outside)
        tracker.finish(outside, tracker.begin(outside), false)
        failSerialization(outside)
        tracker.finish(outside, older, true)
        assertEquals(FinalSaveResult.ChunkSaveFailed, final())

        val lateFailure = tracker.begin(outside)
        tracker.finish(outside, tracker.begin(outside), true)
        failSerialization(outside)
        tracker.finish(outside, lateFailure, false)
        assertEquals(FinalSaveResult.Success, final())
    }
}
