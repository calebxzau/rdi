package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.gui.screens.worldselection.WorldOpenFlows
import net.minecraft.world.level.storage.LevelStorageSource
import org.slf4j.LoggerFactory
import java.nio.file.Files
import java.nio.file.Path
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
                val player = minecraft.user.profileId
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
                            val local = if (host.lastHostId == player) findLocalWorld(minecraft.gameDirectory.toPath(), host) else null
                            if (local != null) {
                                val latest = client.getHost(id).getOrThrow()
                                if (latest.state != "Offline" || latest.takeover != null || latest.lastHostId != player ||
                                    latest.checkpointSequence != host.checkpointSequence || latest.checkpointCycleId != host.checkpointCycleId) {
                                    check(System.nanoTime() < deadline) { "房间状态已变化，请稍后重试" }
                                    continue
                                }
                            }
                            minecraft.execute {
                                if (minecraft.screen !== screen) return@execute
                                if (local == null) {
                                    DmTakeoverService.beginManual(id, config, title)
                                } else {
                                    WorldOpenFlows(minecraft, LevelStorageSource.createDefault(local.first))
                                        .openWorld(local.second) { minecraft.setScreen(DmJoinScreen(title, id, initialMessage = "无法打开本地存档，请重试")) }
                                }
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

    private fun findLocalWorld(gameDirectory: Path, host: DmHostInfo): Pair<Path, String>? {
        fun matches(world: Path): Boolean = DmWorldAssociationStore.read(world).fold(
            onSuccess = { association -> association?.hostId == host.id && association.matchesLatest(host.checkpointSequence, host.checkpointCycleId) },
            onFailure = { error ->
                logger.warn("Cannot read DM world association in {}", world, error)
                false
            },
        )
        val cache = DmWorldCache(gameDirectory, host.id)
        if (host.checkpointSequence > 0 && cache.isPrepared && matches(cache.world)) return cache.directory to DmWorldCache.WORLD_NAME
        val saves = gameDirectory.resolve("saves")
        if (!Files.isDirectory(saves)) return null
        return Files.list(saves).use { directories ->
            directories.filter { Files.isDirectory(it) && matches(it) }
                .findFirst().orElse(null)?.let { saves to it.fileName.toString() }
        }
    }
}
