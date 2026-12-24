package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.syncchunk.DmBuildSuggestions.Signal
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DmBuildSuggestionsTest {
    private val base = SyncChunkKey("minecraft:overworld", -1, 0)

    @Test
    fun remindersArePerPlayerAndPauseCountMatchesTheUnmarkedList() {
        val suggestions = DmBuildSuggestions()
        assertTrue(suggestions.firstHintFor(UUID(0, 1)))
        assertFalse(suggestions.firstHintFor(UUID(0, 1)))
        assertTrue(suggestions.firstHintFor(UUID(0, 2)))
        suggestions.placed(base, 1, Signal.Bed)
        suggestions.placed(base.copy(chunkX = 0), 2, null)
        assertEquals(1, suggestions.unmarkedCount(emptySet()))
        assertEquals(0, suggestions.unmarkedCount(setOf(base)))
        assertEquals("主世界 X=-8 Z=8", SyncChunkIntegratedCommands.location(base))
    }

    @Test
    fun onlyDistinctConstructionPositionsTriggerOnce() {
        val suggestions = DmBuildSuggestions()
        repeat(30) { assertFalse(suggestions.placed(base, 0, null)) }
        for (pos in 1L..14L) assertFalse(suggestions.placed(base, pos, null))
        assertTrue(suggestions.unmarked(emptySet()).isEmpty())
        assertTrue(suggestions.placed(base, 15, null))
        assertFalse(suggestions.placed(base, 16, Signal.BlockEntity))
        assertEquals(setOf(Signal.Construction, Signal.BlockEntity), suggestions.unmarked(emptySet()).single().reasons)
    }

    @Test
    fun manualSelectionsAreNeverModifiedAndDimensionsAreIndependent() {
        val suggestions = DmBuildSuggestions()
        val nether = base.copy(dimensionId = "minecraft:the_nether")
        val selected = mutableSetOf(base)
        assertTrue(suggestions.placed(base, 1, Signal.Bed))
        assertTrue(suggestions.placed(nether, 1, Signal.Transport))
        assertEquals(nether, suggestions.unmarked(selected).single().key)
        assertEquals(setOf(base), selected)
        assertTrue(DmBuildSuggestions().unmarked(emptySet()).isEmpty())
    }

    @Test
    fun observationsAreBoundedDuringLongSessions() {
        val suggestions = DmBuildSuggestions(capacity = 2)
        repeat(3) { suggestions.placed(base.copy(chunkX = it), 0, Signal.Bed) }
        assertEquals(listOf(1, 2), suggestions.unmarked(emptySet()).map { it.key.chunkX })
    }
}
