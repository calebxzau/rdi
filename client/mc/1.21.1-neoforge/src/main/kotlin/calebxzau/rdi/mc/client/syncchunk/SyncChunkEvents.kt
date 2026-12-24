package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.dm.DmSyncUi
import calebxzau.rdi.mc.client.syncchunk.DmBuildSuggestions.Signal
import net.minecraft.client.server.IntegratedServer
import net.minecraft.core.registries.BuiltInRegistries
import net.minecraft.network.chat.Component
import net.minecraft.tags.BlockTags
import net.minecraft.world.level.block.BedBlock
import net.minecraft.world.level.block.state.BlockState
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
        val server = player.server as? IntegratedServer ?: return
        if (SyncChunkService.hasSnapshot(server)) {
            SyncChunkService.sendSyncChunksTo(player)
            val snapshot = SyncChunkService.backupSnapshot(server).getOrElse { return }
            val notice = if (snapshot.chunks.isEmpty()) DmSyncUi.emptyNotice
                else "当前已标记${snapshot.chunks.size}个同步区块。换房主或重开后只保留标记区块和每位玩家最后位置周围3×3区块。"
            player.sendSystemMessage(Component.literal(notice))
        }
    }

    @SubscribeEvent(priority = EventPriority.LOWEST)
    @JvmStatic
    fun onPlace(event: BlockEvent.EntityPlaceEvent) {
        val player = event.entity as? ServerPlayer ?: return
        if (player is FakePlayer || player.serverLevel() !== event.level || !SyncChunkService.isDmHost(player)) return
        val snapshots = if (event is BlockEvent.EntityMultiPlaceEvent) event.replacedBlockSnapshots else listOf(event.blockSnapshot)
        for (snapshot in snapshots) {
            val state = snapshot.currentState
            if (state.isAir || state.block == snapshot.state.block) continue
            SyncChunkService.recordPlacement(player, snapshot.pos, signal(state))
        }
    }

    private fun signal(state: BlockState): Signal? {
        if (state.block is BedBlock) return Signal.Bed
        val suffix = BuiltInRegistries.BLOCK.getKey(state.block).path.substringAfterLast('_')
        if (state.`is`(BlockTags.RAILS) || suffix == "pipe" || suffix == "cable" || suffix == "shaft") return Signal.Transport
        return if (state.hasBlockEntity()) Signal.BlockEntity else null
    }
}
