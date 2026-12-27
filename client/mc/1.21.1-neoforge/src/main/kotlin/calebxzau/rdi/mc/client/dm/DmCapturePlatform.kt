package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.mixin.AccessorDmAdvancements
import calebxzau.rdi.mc.client.mixin.AccessorDmStorage
import calebxzau.rdi.mc.client.mixin.AccessorEntityStorage
import calebxzau.rdi.mc.client.mixin.AccessorSectionStorage
import com.mojang.serialization.JsonOps
import net.minecraft.client.server.IntegratedServer
import net.minecraft.nbt.CompoundTag
import net.minecraft.server.level.ChunkHolder
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.entity.ai.village.poi.PoiManager
import net.minecraft.world.level.chunk.LevelChunk
import net.minecraft.world.level.chunk.status.ChunkStatus
import net.minecraft.world.level.chunk.storage.EntityStorage

internal object DmCapturePlatform {
    fun terrainPreparation() = DmTerrainPreparation(DmTerrainCache())

    fun preloadPalette(buffer: DmNbtBuffer, bytes: ByteArray) {
        buffer.freeze(CompoundTag().apply { put("palette", DmPaletteTag(bytes)) })
    }

    fun saveFuture(holder: ChunkHolder) = holder.saveSyncFuture
    fun readyForSaving(holder: ChunkHolder) = holder.isReadyForSaving
    fun retained(holder: ChunkHolder) = holder.latestChunk
    fun isFull(chunk: LevelChunk) = chunk.persistedStatus == ChunkStatus.FULL

    fun entityWorker(storage: EntityStorage) =
        ((storage as AccessorEntityStorage).`rdi$getSimpleRegionStorage`() as AccessorDmStorage).`rdi$worker`()

    fun poiWorker(poi: PoiManager) =
        ((poi as AccessorSectionStorage).`rdi$getSimpleRegionStorage`() as AccessorDmStorage).`rdi$worker`()

    fun bossEvents(server: IntegratedServer) = server.customBossEvents.save(server.registryAccess())

    fun advancements(player: ServerPlayer): String {
        val advancements = player.advancements as AccessorDmAdvancements
        val progress = advancements.`rdi$codec`().encodeStart(JsonOps.INSTANCE, advancements.`rdi$asData`()).getOrThrow()
        return AccessorDmAdvancements.`rdi$gson`().toJson(progress)
    }
}
