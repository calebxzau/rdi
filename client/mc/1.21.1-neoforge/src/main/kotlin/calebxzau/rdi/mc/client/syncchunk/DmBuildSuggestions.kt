package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import java.util.UUID

/**
 * Server-thread observations for this hosting session. A suggestion carries no
 * authority to edit the synchronized list or to extend the checkpoint scope.
 */
internal class DmBuildSuggestions(private val capacity: Int = 2048) {
    enum class Signal(val label: String) {
        BlockEntity("容器或机器"), Bed("床"), Transport("轨道或管线"), Construction("集中施工")
    }

    data class Suggestion(val key: SyncChunkKey, val reasons: Set<Signal>)

    private class Observations {
        val reasons = linkedSetOf<Signal>()
        // Count distinct positions. Replacing the same temporary block must not trigger a suggestion.
        val positions = HashSet<Long>()
    }

    private val reminded = mutableSetOf<UUID>()
    fun firstHintFor(playerId: UUID) = reminded.add(playerId)
    private val byChunk = LinkedHashMap<SyncChunkKey, Observations>(16, 0.75f, true)

    fun placed(key: SyncChunkKey, position: Long, signal: Signal?): Boolean {
        val entry = byChunk.getOrPut(key) { Observations() }
        if (byChunk.size > capacity) byChunk.remove(byChunk.keys.first())
        val first = entry.reasons.isEmpty()
        if (signal != null) entry.reasons.add(signal)
        if (Signal.Construction !in entry.reasons && entry.positions.add(position) && entry.positions.size >= 16) {
            entry.reasons.add(Signal.Construction)
            entry.positions.clear()
        }
        return first && entry.reasons.isNotEmpty()
    }

    fun unmarkedCount(marked: Set<SyncChunkKey>): Int =
        byChunk.count { (key, entry) -> entry.reasons.isNotEmpty() && key !in marked }

    fun unmarked(marked: Set<SyncChunkKey>): List<Suggestion> = byChunk.entries
        .filter { (key, entry) -> entry.reasons.isNotEmpty() && key !in marked }
        .map { (key, entry) -> Suggestion(key, entry.reasons.toSet()) }
        .sortedWith(compareBy({ it.key.dimensionId }, { it.key.chunkX }, { it.key.chunkZ }))
}
