package calebxzau.rdi.mc.client

import net.minecraft.client.Minecraft
import net.minecraft.client.server.IntegratedServer
import net.minecraft.client.gui.components.Button
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.gui.screens.worldselection.CreateWorldScreen
import net.minecraft.network.chat.Component
import net.minecraft.world.level.storage.LevelResource
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.client.event.ClientTickEvent
import net.neoforged.neoforge.event.tick.ServerTickEvent
import java.util.UUID

/** An upload test only samples the isolated client's own integrated server. */
@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
object ModpackTestProbe {
    private val token = System.getProperty("rdi.modpack.test")?.takeIf {
        runCatching { UUID.fromString(it).toString() == it }.getOrDefault(false)
    }
    private val world = System.getProperty("rdi.modpack.world")
    private data class Tick(val server: IntegratedServer, val number: Int, val time: Long)

    @Volatile
    private var latest: Tick? = null
    private var sent: Tick? = null
    private var opening = false
    private var created = false
    private var supplied = emptySet<String>()

    private fun openWorld(mc: Minecraft) {
        if (world != null || created) return
        val screen = mc.screen
        if (!opening && screen is TitleScreen) {
            opening = true
            supplied = mc.gameDirectory.resolve("saves").list()?.toSet().orEmpty()
            CreateWorldScreen.openFresh(mc, screen)
            return
        }
        if (opening && screen is CreateWorldScreen) {
            val create = screen.children().filterIsInstance<Button>().singleOrNull {
                it.active && it.visible && it.message == Component.translatable("selectWorld.create")
            } ?: return
            created = true
            create.onPress()
        }
    }

    @JvmStatic
    @SubscribeEvent
    fun serverTick(event: ServerTickEvent.Post) {
        if (token == null) return
        val server = event.server as? IntegratedServer ?: return
        latest = Tick(server, server.tickCount, System.nanoTime())
    }

    @JvmStatic
    @SubscribeEvent
    fun clientTick(@Suppress("UNUSED_PARAMETER") event: ClientTickEvent.Post) {
        val run = token ?: return
        val mc = Minecraft.getInstance()
        openWorld(mc)
        val tick = latest
        val server = mc.singleplayerServer
        val healthy = server != null && !server.isPublished && !mc.isPaused &&
            mc.player != null && mc.level != null && mc.connection?.connection?.isMemoryConnection == true &&
            tick != null && tick.server === server && System.nanoTime() - tick.time < 1_000_000_000L &&
            server.getWorldPath(LevelResource.ROOT).normalize().fileName.toString().let {
                if (world != null) it == world else opening && it !in supplied
            }
        if (!healthy) {
            if (sent != null) println("RDI_V2_TEST $run reset")
            sent = null
            return
        }
        val previous = sent
        if (previous != null && previous.server !== server) println("RDI_V2_TEST $run reset")
        if (previous?.server === server && tick.number in previous.number..<(previous.number + 5)) return
        sent = tick
        println("RDI_V2_TEST $run ${tick.number}")
    }
}
