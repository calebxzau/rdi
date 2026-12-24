package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.TitleScreen
import org.slf4j.LoggerFactory
import java.io.IOException
import java.util.UUID
import java.util.concurrent.TimeUnit

object DmAutoOpenService {
    private val logger = LoggerFactory.getLogger(DmAutoOpenService::class.java)
    private var started = false

    fun startIfPending() {
        val minecraft = Minecraft.getInstance()
        val title = minecraft.screen as? TitleScreen ?: return
        if (started || minecraft.overlay != null) return
        val raw = System.getProperty("rdi.dm.open") ?: return
        started = true
        val id = runCatching { UUID.fromString(raw) }.getOrElse { error ->
            logger.warn("Invalid DM host launch parameter", error)
            minecraft.setScreen(DmJoinScreen(title, initialMessage = "房间ID无效"))
            return
        }
        minecraft.setScreen(DmJoinScreen(title, id, autoJoin = true, waitForHost = true))
    }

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
                host.takeover != null -> "正在等待接管完成…"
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
