package calebxzau.rdi.mc.client.dm

import java.io.IOException
import java.util.UUID
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DmJoinScreenTest {
    private val id = UUID.fromString("019b93c4-7e00-7000-8000-000000000001")
    private fun host(state: String?, port: Int? = null, takeover: String? = null) =
        DmHostInfo(id, "房间", state, port, takeover = takeover)

    @Test
    fun onlyOnlineHostsWithAValidPortCanBeJoined() {
        assertEquals(25565, host("Online", 25565).joinPort())
        for (port in listOf(null, 0, 65536)) assertNull(host("Online", port).joinPort())
        for (state in listOf("Leaving", "Unavailable", "Offline", null)) {
            assertNull(host(state, 25565).joinPort())
        }
        assertTrue(host("Leaving", 25565).waitMessage().contains("保存"))
        assertFalse(host("Leaving").canOfferTakeover())
        assertFalse(host("Unavailable").canOfferTakeover())
        assertFalse(host("Offline", takeover = "Claimed").canOfferTakeover())
        assertTrue(host("Offline").canOfferTakeover())
        assertTrue(host("Offline", takeover = "Electing").canOfferTakeover())
    }

    @Test
    fun autoOpenWaitsThroughTemporaryFailuresAndHostTransitions() {
        val online = host("Online", 25565)
        val replies = listOf(
            Result.failure(IOException("timeout")),
            Result.failure(DmHttpStatusException(503)),
            Result.success(host("Unavailable")),
            Result.success(host("Leaving", 25565)),
            Result.success(host("Offline", takeover = "Claimed")),
            Result.success(online),
        ).iterator()
        val messages = mutableListOf<String>()
        val result = DmAutoOpenService.waitForHost(replies::next, messages::add, sleep = {})
        assertEquals(online, result)
        assertEquals(4, messages.size)
        assertTrue(messages.any { it.contains("保存") })
        assertTrue(messages.any { it.contains("接管") })
    }

    @Test
    fun autoOpenStopsAtDeadlineOrPermanentError() {
        var seconds = 0L
        assertFailsWith<IllegalStateException> {
            DmAutoOpenService.waitForHost(
                query = { Result.success(host("Unavailable")) },
                showMessage = {},
                nanoTime = { TimeUnit.SECONDS.toNanos(seconds) },
                sleep = { seconds++ },
            )
        }
        assertEquals(120L, seconds)
        assertFailsWith<DmHttpStatusException> {
            DmAutoOpenService.waitForHost({ Result.failure(DmHttpStatusException(403)) }, {}, sleep = { error("unexpected retry") })
        }
    }

    @Test
    fun pauseMenuDistinguishesUnloadedEmptyAndConfirmedLists() {
        assertTrue(DmSyncUi.chunkLabel(null, null).contains("未加载"))
        assertTrue(DmSyncUi.chunkLabel(0, false).contains("警告"))
        assertTrue(DmSyncUi.chunkLabel(0, false).contains("/rdi host chunk add"))
        assertTrue(DmSyncUi.chunkLabel(7, true).contains("脚下区块已标记"))
        assertTrue(DmSyncUi.chunkLabel(7, false).contains("脚下区块未标记"))
        assertTrue(DmSyncUi.chunkLabel(7, null).contains("状态未知"))
        assertTrue(DmSyncUi.confirmationLabel(null).contains("尚未确认"))
        assertTrue(DmSyncUi.confirmationLabel(0).contains("0秒前"))
    }
}
