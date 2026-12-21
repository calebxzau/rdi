package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.TitleScreen
import org.slf4j.LoggerFactory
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
        val screen = DmJoinScreen(title, id, initialMessage = "正在查询房间…", waiting = true)
        minecraft.setScreen(screen)
        Thread.startVirtualThread {
            runCatching {
                val config = DmConfig.fromSystemProperty().getOrThrow() ?: error("DM服务器未配置")
                val client = DmHttpClient(config)
                val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(120)
                while (minecraft.screen === screen) {
                    val host = client.getHost(id).getOrThrow()
                    when {
                        host.state == "Online" && host.gamePort in 1..65535 -> {
                            minecraft.execute {
                                if (minecraft.screen === screen) minecraft.setScreen(DmJoinScreen(title, id, autoJoin = true))
                            }
                            return@startVirtualThread
                        }
                        host.state == "Leaving" || host.takeover != null -> {
                            check(System.nanoTime() < deadline) { "等待房主保存或接管超时，请稍后重试" }
                            minecraft.execute { screen.showMessage("正在等待房主保存或接管…") }
                            Thread.sleep(1000)
                        }
                        host.state == "Offline" -> {
                            minecraft.execute {
                                if (minecraft.screen === screen) DmTakeoverService.beginManual(id, config, title)
                            }
                            return@startVirtualThread
                        }
                        else -> error("暂时无法确认房间状态，请稍后重试")
                    }
                }
            }.onFailure { error ->
                logger.warn("Unable to open DM host {}", id, error)
                minecraft.execute {
                    if (minecraft.screen === screen) minecraft.setScreen(
                        DmJoinScreen(title, id, initialMessage = error.message ?: "无法打开房间，请稍后重试")
                    )
                }
            }
        }
    }
}
