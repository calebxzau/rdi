package calebxzau.rdi.mc.client.dm

import java.util.UUID
import java.util.concurrent.TimeUnit

/** Snapshot for the current host connection. A missing count means the list is still loading. */
data class DmCheckpointStatus(
    val status: String,
    val syncChunkCount: Int?,
    val secondsSinceConfirmation: Long?,
    val intervalSeconds: Long,
    val lastError: String?,
)

data class DmTemporarySlotBlocker(val playerId: UUID, val name: String, val reason: String) {
    val description get() = "$name（$reason）"
}

/** One instance per binding. Only the server thread observes live slots and sends messages. */
internal class DmCheckpointAlerts(private val host: UUID) {
    private val blockedSince = mutableMapOf<UUID, Long>()
    private val notifiedAt = mutableMapOf<UUID, Long>()
    private var deferredSince: Long? = null
    val waitingForSlots get() = blockedSince.isNotEmpty()

    fun observe(now: Long, players: List<DmTemporarySlotBlocker>): Map<UUID, String> {
        deferredSince = null
        blockedSince.keys.retainAll(players.map { it.playerId }.toSet())
        val overdue = players.filter { now - blockedSince.getOrPut(it.playerId) { now } >= FIRST_NOTICE }
        if (overdue.isEmpty()) return emptyMap()
        val messages = mutableMapOf<UUID, String>()
        if (shouldNotify(host, now)) {
            val details = overdue.joinToString { it.description }
            messages[host] = "世界同步已等待至少30秒，请清空临时槽位。$details"
        }
        for (player in overdue) {
            if (player.playerId != host && shouldNotify(player.playerId, now)) {
                messages[player.playerId] = "世界同步正在等待你清空临时槽位。请放回物品并关闭界面（${player.reason}）"
            }
        }
        return messages
    }

    /** Called only when a due checkpoint cannot proceed. Normal scheduled intervals are idle. */
    fun deferred(now: Long, reason: String): Map<UUID, String> {
        blockedSince.clear()
        val since = deferredSince ?: now.also { deferredSince = it }
        if (now - since < FIRST_NOTICE || !shouldNotify(host, now)) return emptyMap()
        return mapOf(host to "世界同步已等待至少30秒。$reason")
    }

    fun failure(now: Long, reason: String): Map<UUID, String> {
        deferredSince = null
        blockedSince.clear()
        if (!shouldNotify(host, now)) return emptyMap()
        return mapOf(host to "世界同步失败，房间存档可能落后。$reason")
    }

    fun confirmed(): Map<UUID, String> {
        deferredSince = null
        blockedSince.clear()
        val messages = notifiedAt.keys.associateWith { "世界同步已恢复，最新存档已确认" }
        notifiedAt.clear()
        return messages
    }

    private fun shouldNotify(player: UUID, now: Long): Boolean {
        val previous = notifiedAt[player]
        if (previous != null && now - previous < REMINDER_INTERVAL) return false
        notifiedAt[player] = now
        return true
    }

    private companion object {
        val FIRST_NOTICE = TimeUnit.SECONDS.toNanos(30)
        val REMINDER_INTERVAL = TimeUnit.SECONDS.toNanos(120)
    }
}
