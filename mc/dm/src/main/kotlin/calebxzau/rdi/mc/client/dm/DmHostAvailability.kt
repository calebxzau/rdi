package calebxzau.rdi.mc.client.dm

import org.slf4j.LoggerFactory
import java.io.IOException
import java.util.concurrent.TimeUnit

internal object DmHostAvailability {
    private val logger = LoggerFactory.getLogger(DmHostAvailability::class.java)

    /** The join screen owns the worker and interrupts it when the player goes back. */
    internal fun waitForHost(
        query: () -> Result<DmHostInfo>,
        showMessage: (String) -> Unit,
        nanoTime: () -> Long = System::nanoTime,
        sleep: () -> Unit = { Thread.sleep(1000) },
    ): DmHostInfo {
        val deadline = nanoTime() + TimeUnit.SECONDS.toNanos(120)
        var lastMessage: String? = null
        while (nanoTime() < deadline) {
            val host = query().getOrElse { error ->
                if (!isTemporary(error)) throw error
                logger.debug("Temporary DM host lookup failure", error)
                null
            }
            val message = when {
                host == null -> "房间服务暂时不可用，正在重试…"
                host.state == "Leaving" -> "房主正在保存，等待保存完成…"
                host.joinPort() != null -> return host
                host.takeover != null -> "其他玩家正在打开房间，稍后会自动进入…"
                host.state == "Offline" -> return host
                else -> "暂时无法确认房间状态，正在重试…"
            }
            if (message != lastMessage) {
                showMessage(message)
                lastMessage = message
            }
            sleep()
        }
        error("等待房间超时，请稍后重试")
    }

    private fun isTemporary(error: Throwable): Boolean = when (error) {
        is IOException -> true
        is DmHttpStatusException -> error.status == 429 || error.status in 500..599
        else -> false
    }
}

internal fun DmHostInfo.joinPort(): Int? = gamePort?.takeIf { state == "Online" && it in 1..65535 }

internal fun DmHostInfo.canOfferTakeover(): Boolean =
    state == "Offline" && (takeover == null || takeover == "Electing")

internal fun DmHostInfo.waitMessage(): String = when {
    state == "Leaving" -> "房主正在保存，请稍后重试"
    takeover != null -> "正在接管房间，请稍后重试"
    else -> "暂时无法确认房间状态，请稍后重试"
}
