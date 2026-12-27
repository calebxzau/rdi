package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import net.minecraft.client.server.IntegratedServer
import net.minecraft.core.registries.Registries
import net.minecraft.resources.ResourceKey
import net.minecraft.resources.ResourceLocation
import net.minecraft.nbt.CompoundTag
import net.minecraft.server.level.ServerLevel
import net.minecraft.world.level.chunk.LevelChunk

internal interface DmTerrainCacheAccess {
    fun clear()
    fun evict(key: SyncChunkKey)
    fun retain(keep: Set<SyncChunkKey>)
    fun prepare(level: ServerLevel, key: SyncChunkKey)
    fun beginCapture(keep: Set<SyncChunkKey>)
    fun serialize(level: ServerLevel, chunk: LevelChunk): CompoundTag
    fun hits(): Int
    fun bytes(): Long
}

/** A speculative pass. Only the first checkpoint can wait for it, and only for one window. */
internal class DmTerrainPreparation(
    val cache: DmTerrainCacheAccess,
    private val clock: () -> Long = System::nanoTime,
) {
    private var initial = true
    private var pending: Iterator<SyncChunkKey>? = null
    private var deadline = 0L

    fun inWindow(now: Long, due: Long): Boolean =
        pending != null || now >= due || (!initial && due - now <= WINDOW_NANOS)

    fun needsScope(now: Long, due: Long): Boolean =
        pending == null && (initial || now < due) && inWindow(now, due)

    fun start(now: Long, due: Long, keep: Set<SyncChunkKey>) {
        cache.retain(keep)
        pending = keep.iterator()
        deadline = if (initial) now + WINDOW_NANOS else due
    }

    /** At most one slice per server tick. A single column can exceed the soft budget. */
    fun ready(now: Long, due: Long, prepare: (SyncChunkKey) -> Unit): Boolean {
        val cursor = pending ?: return now >= due
        if (now < deadline && cursor.hasNext()) {
            val started = clock()
            var count = 0
            do {
                prepare(cursor.next())
                count++
            } while (count < 16 && cursor.hasNext() && clock() - started < 1_500_000L)
            // Keep the last preparation slice off the capture tick.
            return false
        }
        return initial || now >= due
    }

    fun prepare(owner: IntegratedServer, key: SyncChunkKey) {
        val id = ResourceLocation.tryParse(key.dimensionId) ?: return
        val level = owner.getLevel(ResourceKey.create(Registries.DIMENSION, id)) ?: return
        cache.prepare(level, key)
    }

    fun finish() {
        initial = false
        pending = null
    }

    companion object {
        const val WINDOW_NANOS = 5L * DmWorldSyncTiming.NANOS_PER_SECOND
    }
}
