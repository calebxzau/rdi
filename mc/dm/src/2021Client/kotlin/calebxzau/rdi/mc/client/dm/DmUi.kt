package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.Button
import org.slf4j.LoggerFactory

object DmUi {
    private val logger = LoggerFactory.getLogger(DmUi::class.java)

    // Both solo and DM use a placeholder in rdi.play. Only a regular host routes through that address.
    @JvmStatic
    fun useLegacyHost(): Boolean = DmAutoOpenService.launch == null && System.getProperty("rdi.dm.pack") == null

    @JvmStatic
    fun isEnabled(): Boolean = DmConfig.fromSystemProperty().mapCatching { config ->
        if (config != null && DmGame.requiresLauncher) DmIpc.validateLauncher(config)
        config != null
    }.getOrElse { error ->
        logger.error("Invalid DM configuration; DM UI disabled", error)
        false
    }

    @JvmStatic
    fun createJoinButton(screenWidth: Int, hasHost: Boolean): Button = Button.builder(
        net.minecraft.network.chat.Component.literal(if (hasHost) "加入其他房间" else "加入房间"),
    ) {
        val current = Minecraft.getInstance().screen
        if (current != null) {
            val screen = if (DmPrefetchMode.requested) DmAutoOpenService.launch?.screen(current) else DmJoinScreen(current)
            if (screen != null) Minecraft.getInstance().setScreen(screen)
        }
    }.bounds(if (hasHost) screenWidth / 2 + 104 else screenWidth / 2 - 100, 0,
        if (hasHost) minOf(100, screenWidth / 2 - 106) else 200, 20).build()
}
