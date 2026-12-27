package calebxzau.rdi.mc.client.dm

import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DmTakeoverServiceTest {
    private val id = UUID.fromString("0199a000-0000-7000-8000-000000000001")

    @Test
    fun launcherMustRevalidateTheSameClaimAndVersionInTheManagedWorld() {
        val claim = UUID.fromString("0199a000-0000-7000-8000-000000000002")
        val path = "rdi/dm/hosting/$id/world"
        fun ready(world: String = path, lease: UUID = claim, sequence: Int = 1) = buildJsonObject {
            put("state", "Ready")
            put("world", world)
            put("claimId", lease.toString())
            putJsonObject("confirmed") {
                put("sequence", sequence)
                put("cycleId", id.toString())
                put("manifestSha1", "ab".repeat(20))
            }
        }
        val result = DmTakeoverService.verifyLauncherWorld(id, ready()) {
            assertEquals(claim, it)
            ready()
        }
        assertEquals(1u, result.version.sequence)
        assertFailsWith<IllegalStateException> {
            DmTakeoverService.verifyLauncherWorld(id, ready(world = "saves/world")) { error("invalid path") }
        }
        for (changed in listOf(ready(lease = id), ready(sequence = 2), ready(world = "$path/../world"))) {
            assertFailsWith<IllegalStateException> {
                DmTakeoverService.verifyLauncherWorld(id, ready()) { changed }
            }
        }
    }

    @Test
    fun onlyLostClaimsRestartCancelledDownloads() {
        val cancelled = java.util.concurrent.CancellationException()
        assertTrue(DmTakeoverService.shouldReclaim(cancelled, true))
        assertFalse(DmTakeoverService.shouldReclaim(cancelled, false))
        assertFalse(DmTakeoverService.shouldReclaim(java.nio.file.FileSystemException("disk"), true))
        assertTrue(DmTakeoverService.shouldReclaim(
            calebxzau.rdi.mc.client.syncchunk.SyncChunkRequestError("ClaimRequired", "expired"), false))
    }

    private fun host(state: String?, gamePort: Int? = null, takeover: String? = null) =
        DmHostInfo(id, "room", state, gamePort, takeover = takeover)

    @Test
    fun grantedClaimWaitsOnlyForBrieflyUnavailableCheckpoints() {
        var waits = 0
        val offline = DmTakeoverService.readClaimedHost({ false }, { waits++ }) {
            host(if (waits < 2) "Unavailable" else "Offline")
        }
        assertEquals("Offline", offline.state)
        assertEquals(2, waits)
        for (state in listOf("Online", "Leaving")) {
            assertEquals(state, DmTakeoverService.readClaimedHost({ false }, { error("unexpected retry") }) { host(state) }.state)
        }
        waits = 0
        val busy = DmTakeoverService.readClaimedHost({ false }, { waits++ }) { host("Unavailable") }
        assertEquals("Unavailable", busy.state)
        assertEquals(8, waits)
        kotlin.test.assertFailsWith<java.util.concurrent.CancellationException> {
            DmTakeoverService.readClaimedHost({ true }, { error("unexpected retry") }) { error("cancelled") }
        }
    }

    @Test
    fun takesOverOnlyWhenTheHostIsReportedOffline(): Unit {
        assertEquals(DmTakeoverService.Step.Claim, DmTakeoverService.afterDisconnect(host("Offline"), 0))
        assertEquals(DmTakeoverService.Step.WaitForHost, DmTakeoverService.afterDisconnect(host("Unavailable"), 0))
        // A host that saves and quits stays "Leaving" while it uploads the final checkpoint.
        assertEquals(DmTakeoverService.Step.WaitForHost, DmTakeoverService.afterDisconnect(host("Leaving"), 0))
        assertFalse(DmTakeoverService.canStartManually(host("Leaving")))
    }

    @Test
    fun anOnlineAnswerRightAfterTheDisconnectMayStillBeStale(): Unit {
        val grace = DmTakeoverService.ONLINE_GRACE_MILLIS
        assertEquals(DmTakeoverService.Step.WaitForHost, DmTakeoverService.afterDisconnect(host("Online", 26000), 0))
        assertEquals(DmTakeoverService.Step.WaitForHost, DmTakeoverService.afterDisconnect(host("Online", 26000), grace - 1))
        assertEquals(DmTakeoverService.Step.Abort, DmTakeoverService.afterDisconnect(host("Online", 26000), grace))
        // The late offline report still leads to a takeover.
        assertEquals(DmTakeoverService.Step.Claim, DmTakeoverService.afterDisconnect(host("Offline"), grace - 1))
    }

    @Test
    fun theJoinScreenOffersATakeoverOnlyForAnOfflineHost(): Unit {
        assertTrue(DmTakeoverService.canStartManually(host("Offline")))
        assertTrue(DmTakeoverService.canStartManually(host("Offline", takeover = "Electing")))
        assertFalse(DmTakeoverService.canStartManually(host("Online", 26000)))
        assertFalse(DmTakeoverService.canStartManually(host("Unavailable")))
        assertFalse(DmTakeoverService.canStartManually(host(null)))
    }

    @Test
    fun losersReconnectToTheNewHostOrClaimAgainWhenTheWinnerGivesUp(): Unit {
        assertEquals(DmTakeoverService.Step.Reconnect, DmTakeoverService.whileOthersTakeOver(host("Online", 26001)))
        assertEquals(DmTakeoverService.Step.WaitForHost, DmTakeoverService.whileOthersTakeOver(host("Offline", takeover = "Claimed")))
        assertEquals(DmTakeoverService.Step.Claim, DmTakeoverService.whileOthersTakeOver(host("Offline")))
        assertEquals(DmTakeoverService.Step.WaitForHost, DmTakeoverService.whileOthersTakeOver(host("Unavailable")))
    }
}
