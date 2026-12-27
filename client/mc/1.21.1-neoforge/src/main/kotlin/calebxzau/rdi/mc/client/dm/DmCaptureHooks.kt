package calebxzau.rdi.mc.client.dm

import net.minecraft.nbt.CompoundTag
import net.minecraft.server.level.ServerLevel
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.inventory.Slot
import net.minecraft.world.level.chunk.LevelChunk
import net.minecraft.world.level.storage.WorldData
import net.neoforged.neoforge.common.CommonHooks
import net.neoforged.neoforge.common.NeoForge
import net.neoforged.neoforge.event.EventHooks
import net.neoforged.neoforge.event.level.ChunkDataEvent
import net.neoforged.neoforge.event.level.LevelEvent
import net.neoforged.neoforge.items.SlotItemHandler
import java.io.File

internal object DmCaptureHooks {
    fun isPersistentSlot(slot: Slot) = slot is SlotItemHandler

    fun writeAdditionalLevelData(world: WorldData, root: CompoundTag) =
        CommonHooks.writeAdditionalLevelSaveData(world, root)

    fun playerSaving(player: ServerPlayer, directory: File) =
        EventHooks.firePlayerSavingEvent(player, directory, player.stringUUID)

    fun levelSaving(level: ServerLevel) {
        NeoForge.EVENT_BUS.post(LevelEvent.Save(level))
    }

    fun chunkSaving(level: ServerLevel, chunk: LevelChunk, tag: CompoundTag) {
        NeoForge.EVENT_BUS.post(ChunkDataEvent.Save(chunk, level, tag))
    }
}
