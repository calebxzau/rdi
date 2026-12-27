package calebxzau.rdi.mc.client.dm

import net.minecraft.nbt.CompoundTag
import net.minecraft.server.level.ServerLevel
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.inventory.Slot
import net.minecraft.world.level.chunk.LevelChunk
import net.minecraft.world.level.storage.WorldData
import java.io.File

internal object DmCaptureHooks {
    fun isPersistentSlot(slot: Slot) = false
    fun writeAdditionalLevelData(world: WorldData, root: CompoundTag) = Unit
    fun playerSaving(player: ServerPlayer, directory: File) = Unit
    fun levelSaving(level: ServerLevel) = Unit
    fun chunkSaving(level: ServerLevel, chunk: LevelChunk, tag: CompoundTag) = Unit
}
