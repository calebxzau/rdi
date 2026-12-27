package calebxzau.rdi.mc.client.syncchunk

import net.neoforged.bus.api.EventPriority
import net.neoforged.neoforge.common.util.FakePlayer
import net.neoforged.neoforge.event.level.BlockEvent
import net.minecraft.server.level.ServerPlayer
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.event.entity.player.PlayerEvent

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
object SyncChunkEvents {
    @SubscribeEvent
    @JvmStatic
    fun onPlayerJoin(event: PlayerEvent.PlayerLoggedInEvent) {
        val player = event.entity as? ServerPlayer ?: return
        SyncChunkService.onJoin(player)
    }

    @SubscribeEvent(priority = EventPriority.LOWEST)
    @JvmStatic
    fun onPlace(event: BlockEvent.EntityPlaceEvent) {
        val player = event.entity as? ServerPlayer ?: return
        if (player is FakePlayer || player.serverLevel() !== event.level || !SyncChunkService.isDmHost(player)) return
        val snapshots = if (event is BlockEvent.EntityMultiPlaceEvent) event.replacedBlockSnapshots else listOf(event.blockSnapshot)
        for (snapshot in snapshots) {
            SyncChunkService.recordPlacement(player, snapshot.pos, snapshot.state, snapshot.currentState)
        }
    }
}
