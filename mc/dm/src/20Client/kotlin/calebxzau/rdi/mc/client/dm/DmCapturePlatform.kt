package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.mixin.AccessorDmAdvancements
import calebxzau.rdi.mc.client.mixin.AccessorEntityStorage
import calebxzau.rdi.mc.client.mixin.AccessorSectionStorage
import com.google.gson.Gson
import net.minecraft.SharedConstants
import net.minecraft.advancements.Advancement
import net.minecraft.advancements.AdvancementProgress
import net.minecraft.client.server.IntegratedServer
import net.minecraft.server.level.ChunkHolder
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.entity.ai.village.poi.PoiManager
import net.minecraft.world.level.chunk.ChunkStatus
import net.minecraft.world.level.chunk.LevelChunk
import net.minecraft.world.level.chunk.storage.EntityStorage

internal object DmCapturePlatform {
    // Use vanilla ChunkSerializer.write for every live column on 1.20.1.
    fun terrainPreparation(): DmTerrainPreparation? = null

    @Suppress("UNUSED_PARAMETER")
    fun preloadPalette(buffer: DmNbtBuffer, bytes: ByteArray) = Unit

    fun saveFuture(holder: ChunkHolder) = holder.chunkToSave
    fun readyForSaving(holder: ChunkHolder) = holder.chunkToSave.isDone
    fun retained(holder: ChunkHolder) = holder.chunkToSave.getNow(null)
    fun isFull(chunk: LevelChunk) = chunk.status == ChunkStatus.FULL

    fun entityWorker(storage: EntityStorage) = (storage as AccessorEntityStorage).`rdi$worker`()
    fun poiWorker(poi: PoiManager) = (poi as AccessorSectionStorage).`rdi$worker`()
    fun bossEvents(server: IntegratedServer) = server.customBossEvents.save()

    fun advancements(player: ServerPlayer): String {
        val progress = (player.advancements as AccessorDmAdvancements).`rdi$progress`()
        return advancements(progress, AccessorDmAdvancements.`rdi$gson`())
    }

    internal fun advancements(progress: Map<Advancement, AdvancementProgress>, gson: Gson): String {
        val saved = progress.filterValues { it.hasProgress() }.mapKeys { it.key.id }
        val json = gson.toJsonTree(saved)
        json.asJsonObject.addProperty("DataVersion", SharedConstants.getCurrentVersion().dataVersion.version)
        return gson.toJson(json)
    }
}
