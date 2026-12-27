package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.DisconnectedScreen
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.network.chat.Component
import org.slf4j.LoggerFactory
import java.util.UUID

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
    internal val launch = System.getProperty("rdi.dm.open")?.let(::DmLaunch)
    private val available by lazy { !DmGame.requiresLauncher || DmUi.isEnabled() }

    fun startIfPending() {
        val target = launch ?: return
        if (!available) return
        val minecraft = Minecraft.getInstance()
        val title = minecraft.screen as? TitleScreen ?: return
        if (minecraft.overlay != null) return
        target.screen(title, automatic = true)?.let(minecraft::setScreen)
    }

    fun validatePrefetch(config: DmConfig, host: UUID) {
        if (DmPrefetchMode.requested) {
            DmPrefetchMode.validate(System.getProperty("rdi.dm.prefetch"), launch?.id, config, host)
        }
    }
}
