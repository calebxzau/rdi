package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.DisconnectedScreen
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.network.chat.Component
import org.slf4j.LoggerFactory
import java.io.IOException
import java.util.UUID
import java.util.concurrent.TimeUnit

/** Only the first automatic attempt is consumed. The menu keeps the same target until MC exits. */
internal class DmLaunch(raw: String) {
    val id = runCatching { UUID.fromString(raw) }.getOrElse {
        LoggerFactory.getLogger(DmLaunch::class.java).warn("Invalid DM host launch parameter", it)
        null
    }
    private var pending = true
    @Volatile private var name: String? = null
    val label: String get() = name?.let { "进入房间 · $it" } ?: "进入房间"

    fun remember(host: DmHostInfo) {
        if (host.id == id) name = host.name.trim().ifEmpty { null }
    }

    fun screen(parent: Screen, automatic: Boolean = false): Screen? {
        if (automatic && !pending) return null
        pending = false
        if (id == null) {
            return DisconnectedScreen(parent, Component.literal("无法进入房间"), Component.literal("请回到RDI重新点击房间"))
        }
        return DmJoinScreen(parent, launch = this)
    }
}

object DmAutoOpenService {
    private val logger = LoggerFactory.getLogger(DmAutoOpenService::class.java)
    internal val launch = System.getProperty("rdi.dm.open")?.let(::DmLaunch)

    fun startIfPending() {
        val target = launch ?: return
        val minecraft = Minecraft.getInstance()
        val title = minecraft.screen as? TitleScreen ?: return
        if (minecraft.overlay != null) return
        target.screen(title, automatic = true)?.let(minecraft::setScreen)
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
