package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

sealed interface SaveKey {
    data class File(val path: String) : SaveKey
    data class Chunk(val region: String, val slot: Int) : SaveKey {
        init { require(slot in 0..1023) }
    }
}

enum class FinalSaveResult {
    Success, ServerLoopCrashed, ServerStopFailed, PlayerSaveFailed, ChunkSaveFailed,
    WorldDataSaveFailed, SerializationError, IoTimeout
}

/** One instance per integrated server. Never reset generations on reconnect or confirmation. */
class DmSaveHealthTracker {
    data class WriteState(
        val generation: Long,
        val completed: Boolean,
        val succeeded: Boolean,
        val serialization: Boolean,
        val lastSuccessfulWrite: Long = 0,
        val lastWriteFailure: Long = 0,
    ) {
        val serializationOnly get() = serialization && lastWriteFailure <= lastSuccessfulWrite
    }
    private val latest = HashMap<SaveKey, WriteState>()
    private val pending = HashMap<Long, CompletableFuture<Unit>>()
    private var generation = 0L
    private val emptyEntities = HashSet<SaveKey.Chunk>()

    // Vanilla may skip a redundant empty store. This is evidence of absence only,
    // never a successful write capable of clearing a previous error.
    @Synchronized fun entityEmpty(key: SaveKey.Chunk) { emptyEntities.add(key) }
    @Synchronized fun knownEmpty(key: SaveKey.Chunk) = key in emptyEntities
    @Volatile var stopping = false
    @Volatile var stopFailed = false
    @Volatile var stoppedCleanly = false

    @Synchronized fun begin(key: SaveKey): Long {
        if (key is SaveKey.Chunk) emptyEntities.remove(key)
        val id = ++generation
        val previous = latest[key]
        latest[key] = WriteState(
            id, false, false, false,
            previous?.lastSuccessfulWrite ?: 0, previous?.lastWriteFailure ?: 0,
        )
        pending[id] = CompletableFuture()
        return id
    }

    @Synchronized fun finish(key: SaveKey, id: Long, success: Boolean, serialization: Boolean = false) {
        val done = pending.remove(id) ?: return
        // A codec failure may not have submitted a write. Track successful and failed writes
        // by generation even when an older callback arrives after a newer attempt.
        val state = latest.getValue(key)
        val succeeded = success && !serialization
        val newest = id == state.generation
        latest[key] = state.copy(
            completed = newest || state.completed,
            succeeded = if (newest) succeeded else state.succeeded,
            serialization = if (newest) serialization else state.serialization,
            lastSuccessfulWrite = if (succeeded) maxOf(state.lastSuccessfulWrite, id) else state.lastSuccessfulWrite,
            lastWriteFailure = if (!success && !serialization) maxOf(state.lastWriteFailure, id) else state.lastWriteFailure,
        )
        done.complete(Unit)
    }

    @Synchronized fun cutoff() = generation

    /** Snapshot the current submissions only. Later saves belong to the next capture. */
    @Synchronized fun pendingWrites(): CompletableFuture<Void> =
        CompletableFuture.allOf(*pending.values.toTypedArray())

    @Synchronized fun checked(key: SaveKey, cutoff: Long): Long {
        val state = latest[key] ?: return 0L
        check(state.generation <= cutoff && state.succeeded) { "存档写入未完成、失败或超过采集边界 $key $state" }
        return state.generation
    }

    @Synchronized fun checkFiles(cutoff: Long, frozen: Set<String>) {
        latest.keys.forEach { if (it is SaveKey.File && it.path !in frozen) checked(it, cutoff) }
    }

    fun finalResult(tasks: CompletableFuture<Void>, deadline: Long, finalKeep: Set<SyncChunkKey>? = null): FinalSaveResult {
        if (!stopping) return FinalSaveResult.ServerLoopCrashed
        if (stopFailed || !stoppedCleanly) return FinalSaveResult.ServerStopFailed
        return awaitWrites(tasks, deadline, finalKeep)
    }

    fun saveResult(tasks: CompletableFuture<Void>, deadline: Long): FinalSaveResult =
        awaitWrites(tasks, deadline, null)

    private fun awaitWrites(tasks: CompletableFuture<Void>, deadline: Long, finalKeep: Set<SyncChunkKey>?): FinalSaveResult {
        try {
            tasks.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
            while (true) {
                val writes = synchronized(this) {
                    if (pending.isEmpty()) return failure(finalKeep)
                    CompletableFuture.allOf(*pending.values.toTypedArray())
                }
                writes.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
            }
        } catch (_: TimeoutException) {
            return FinalSaveResult.IoTimeout
        } catch (e: InterruptedException) {
            Thread.currentThread().interrupt()
            return FinalSaveResult.IoTimeout
        } catch (_: java.util.concurrent.ExecutionException) {
            return FinalSaveResult.WorldDataSaveFailed
        } catch (_: java.util.concurrent.CancellationException) {
            return FinalSaveResult.WorldDataSaveFailed
        }
    }

    private fun failure(finalKeep: Set<SyncChunkKey>?): FinalSaveResult {
        val key = latest.entries.firstOrNull { (key, state) ->
            !state.succeeded && !(finalKeep != null && state.completed && state.serializationOnly &&
                key is SaveKey.Chunk && DmCheckpointKeepSet.outsideFinalKeep(finalKeep, key))
        }?.key ?: return FinalSaveResult.Success
        return when {
            latest.getValue(key).serializationOnly -> FinalSaveResult.SerializationError
            key is SaveKey.Chunk -> FinalSaveResult.ChunkSaveFailed
            key is SaveKey.File && key.path.substringBefore('/') in setOf("playerdata", "stats", "advancements") ->
                FinalSaveResult.PlayerSaveFailed
            else -> FinalSaveResult.WorldDataSaveFailed
        }
    }
}
