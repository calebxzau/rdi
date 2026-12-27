package calebxzau.rdi.mc.client.dm

import net.minecraft.nbt.CompoundTag
import net.minecraft.server.level.ServerLevel
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.inventory.Slot
import net.minecraft.world.level.chunk.LevelChunk
import net.minecraft.world.level.storage.WorldData
import net.minecraftforge.common.ForgeHooks
import net.minecraftforge.common.MinecraftForge
import net.minecraftforge.event.ForgeEventFactory
import net.minecraftforge.event.level.ChunkDataEvent
import net.minecraftforge.event.level.LevelEvent
import net.minecraftforge.items.SlotItemHandler
import java.io.File

internal object DmCaptureHooks {
    fun isPersistentSlot(slot: Slot) = slot is SlotItemHandler

    fun writeAdditionalLevelData(world: WorldData, root: CompoundTag) =
        ForgeHooks.writeAdditionalLevelSaveData(world, root)

    fun playerSaving(player: ServerPlayer, directory: File) =
        ForgeEventFactory.firePlayerSavingEvent(player, directory, player.stringUUID)

    fun levelSaving(level: ServerLevel) {
        MinecraftForge.EVENT_BUS.post(LevelEvent.Save(level))
    }

    fun chunkSaving(level: ServerLevel, chunk: LevelChunk, tag: CompoundTag) {
        MinecraftForge.EVENT_BUS.post(ChunkDataEvent.Save(chunk, chunk.worldForge ?: level, tag))
    }
}
