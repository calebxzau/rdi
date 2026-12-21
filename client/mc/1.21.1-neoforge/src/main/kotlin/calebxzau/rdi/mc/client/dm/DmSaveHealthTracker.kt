package calebxzau.rdi.mc.client.dm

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
    data class WriteState(val generation: Long, val completed: Boolean, val succeeded: Boolean, val serialization: Boolean)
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
        latest[key] = WriteState(id, false, false, false)
        pending[id] = CompletableFuture()
        return id
    }

    @Synchronized fun finish(key: SaveKey, id: Long, success: Boolean, serialization: Boolean = false) {
        val done = pending.remove(id) ?: return
        if (latest[key]?.generation == id) latest[key] = WriteState(id, true, success && !serialization, serialization)
        done.complete(Unit)
    }

    @Synchronized fun cutoff() = generation
    @Synchronized fun checked(key: SaveKey, cutoff: Long): Long {
        val state = latest[key] ?: return 0L
        check(state.generation <= cutoff && state.succeeded) { "存档写入未完成、失败或超过采集边界 $key $state" }
        return state.generation
    }

    @Synchronized fun checkFiles(cutoff: Long, frozen: Set<String>) {
        latest.keys.forEach { if (it is SaveKey.File && it.path !in frozen) checked(it, cutoff) }
    }

    fun finalResult(tasks: CompletableFuture<Void>, deadline: Long): FinalSaveResult {
        if (!stopping) return FinalSaveResult.ServerLoopCrashed
        if (stopFailed || !stoppedCleanly) return FinalSaveResult.ServerStopFailed
        return saveResult(tasks, deadline)
    }

    fun saveResult(tasks: CompletableFuture<Void>, deadline: Long): FinalSaveResult {
        try {
            tasks.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
            while (true) {
                val writes = synchronized(this) {
                    if (pending.isEmpty()) return failure()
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

    private fun failure(): FinalSaveResult {
        val key = latest.entries.firstOrNull { !it.value.succeeded }?.key ?: return FinalSaveResult.Success
        return when {
            latest.getValue(key).serialization -> FinalSaveResult.SerializationError
            key is SaveKey.Chunk -> FinalSaveResult.ChunkSaveFailed
            key is SaveKey.File && key.path.substringBefore('/') in setOf("playerdata", "stats", "advancements") ->
                FinalSaveResult.PlayerSaveFailed
            else -> FinalSaveResult.WorldDataSaveFailed
        }
    }
}
