package calebxzau.rdi.mc.client.syncchunk

import net.minecraft.client.Minecraft
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.event.RegisterCommandsEvent
import java.util.UUID

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
object SyncChunkIntegratedCommands {
    @SubscribeEvent
    @JvmStatic
    fun register(event: RegisterCommandsEvent) {
        DmSyncChunkCommands.register(event.dispatcher) { _, id -> fetchName(id) }
    }

    /**
     * Blocks on the RDI master: call it off the server thread only. The game's own session service asks
     * the RDI master; the integrated server's `sessionService` is vanilla's and would ask Mojang.
     */
    private fun fetchName(id: UUID): Result<String> = runCatching {
        Minecraft.getInstance().minecraftSessionService.fetchProfile(id, false)?.profile()?.name ?: error("no profile for $id")
    }
}
