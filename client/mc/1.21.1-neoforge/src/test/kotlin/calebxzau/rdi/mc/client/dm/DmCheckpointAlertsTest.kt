package calebxzau.rdi.mc.client.dm

import java.util.UUID
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DmCheckpointAlertsTest {
    private val host = UUID.randomUUID()
    private val alex = DmTemporarySlotBlocker(UUID.randomUUID(), "Alex", "光标携带物品")
    private val steve = DmTemporarySlotBlocker(UUID.randomUUID(), "Steve", "铁砧输入栏有物品")
    private val alerts = DmCheckpointAlerts(host)

    private fun observe(seconds: Long, vararg players: DmTemporarySlotBlocker) =
        alerts.observe(TimeUnit.SECONDS.toNanos(seconds), players.toList())

    @Test
    fun onlyAffectedPlayersReceiveThrottledNoticesAndOneRecovery() {
        assertTrue(observe(0, alex, steve).isEmpty())
        assertTrue(observe(29, alex, steve).isEmpty())
        val first = observe(30, alex, steve)
        assertEquals(setOf(host, alex.playerId, steve.playerId), first.keys)
        assertTrue(first.getValue(host).contains(alex.description))
        assertTrue(first.getValue(host).contains(steve.description))
        assertTrue(first.getValue(steve.playerId).contains(steve.reason))
        assertFalse(first.getValue(steve.playerId).contains(alex.name))
        assertTrue(observe(149, alex, steve).isEmpty())
        assertEquals(setOf(host, alex.playerId), observe(150, alex).keys)
        assertTrue(observe(151).isEmpty())
        assertEquals(first.keys, alerts.confirmed().keys)
        assertTrue(alerts.confirmed().isEmpty())
    }

    @Test
    fun briefReleaseOrPlayerChangeResetsOnlyThatPlayersTimer() {
        assertTrue(observe(0, alex).isEmpty())
        assertTrue(observe(20, steve).isEmpty())
        assertTrue(observe(21, alex, steve).isEmpty())
        assertTrue(observe(49, alex, steve).isEmpty())
        assertEquals(setOf(host, steve.playerId), observe(50, alex, steve).keys)
        assertEquals(setOf(alex.playerId), observe(51, alex, steve).keys)
        assertTrue(observe(52).isEmpty())
        assertFalse(alerts.waitingForSlots)
    }

    @Test
    fun hostBlockingTheirOwnSaveReceivesOneMessage() {
        val blocker = alex.copy(playerId = host)
        observe(0, blocker)
        assertEquals(setOf(host), observe(30, blocker).keys)
        assertEquals(setOf(host), alerts.confirmed().keys)
    }

    @Test
    fun normalIntervalsAndShortDelaysHaveNoRecoveryMessage() {
        assertTrue(observe(0, alex).isEmpty())
        assertTrue(observe(29).isEmpty())
        assertTrue(alerts.confirmed().isEmpty())
        assertTrue(observe(300).isEmpty())
        assertTrue(alerts.confirmed().isEmpty())
    }

    @Test
    fun persistentDeferralsNotifyOnlyHostAndRecoverOnce() {
        for (reason in listOf("自动保存已关闭", "同步区块列表暂不可用", "区块仍在加载、卸载或保存中")) {
            fun defer(seconds: Long) = alerts.deferred(TimeUnit.SECONDS.toNanos(seconds), reason)
            assertTrue(defer(0).isEmpty())
            assertTrue(defer(29).isEmpty())
            assertEquals(setOf(host), defer(30).keys)
            assertTrue(defer(149).isEmpty())
            assertTrue(defer(150).getValue(host).contains(reason))
            assertEquals(setOf(host), alerts.confirmed().keys)
            assertTrue(alerts.confirmed().isEmpty())
        }
    }

    @Test
    fun shortDeferralsResetOnConfirmationOrSlotBlocker() {
        assertTrue(alerts.deferred(0, "自动保存已关闭").isEmpty())
        assertTrue(alerts.confirmed().isEmpty())
        assertTrue(alerts.deferred(TimeUnit.SECONDS.toNanos(300), "自动保存已关闭").isEmpty())
        assertTrue(observe(310, alex).isEmpty())
        assertTrue(alerts.deferred(TimeUnit.SECONDS.toNanos(340), "同步区块列表暂不可用").isEmpty())
        assertFalse(alerts.waitingForSlots)
    }

    @Test
    fun failedSlotInspectionStopsPollingAndRestartsDelayOnRetry() {
        observe(0, alex)
        assertEquals(setOf(host), alerts.failure(TimeUnit.SECONDS.toNanos(20), "读取槽位失败").keys)
        assertFalse(alerts.waitingForSlots)
        assertTrue(observe(22, alex).isEmpty())
        assertTrue(observe(51, alex).isEmpty())
        assertEquals(setOf(alex.playerId), observe(52, alex).keys)
        assertEquals(setOf(host, alex.playerId), alerts.confirmed().keys)
    }

    @Test
    fun failedSyncIsVisibleUntilConfirmationWithoutRepeatedSpamming() {
        val failure = alerts.failure(0, "磁盘写入失败")
        assertEquals(setOf(host), failure.keys)
        assertTrue(failure.getValue(host).contains("磁盘写入失败"))
        assertTrue(alerts.failure(TimeUnit.SECONDS.toNanos(119), "网络故障").isEmpty())
        assertEquals(setOf(host), alerts.failure(TimeUnit.SECONDS.toNanos(120), "序列化失败").keys)
        assertEquals(setOf(host), alerts.confirmed().keys)
        assertTrue(alerts.confirmed().isEmpty())
        assertTrue(DmCheckpointAlerts(host).confirmed().isEmpty())
    }
}
