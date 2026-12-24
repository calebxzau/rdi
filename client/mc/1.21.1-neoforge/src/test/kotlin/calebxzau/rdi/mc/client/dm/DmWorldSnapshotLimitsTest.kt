package calebxzau.rdi.mc.client.dm

import kotlin.test.Test
import kotlin.test.assertFails
import kotlin.test.assertTrue

class DmWorldSnapshotLimitsTest {
    @Test
    fun rejectsNonPositivePublishedLimits(): Unit {
        val valid = DmWorldSnapshotLimits(1, 1, 1, 1, 1, 1, 1, 1)
        validateWorldSnapshotLimits(valid)
        assertFails { validateWorldSnapshotLimits(valid.copy(maxWorldEntries = 0)) }
        assertFails { validateWorldSnapshotLimits(valid.copy(maxPathBytes = 0)) }
        assertFails { validateWorldSnapshotLimits(valid.copy(maxPathDepth = -1)) }
        assertTrue(valid.maxUploadBytes > 0)
    }
}
