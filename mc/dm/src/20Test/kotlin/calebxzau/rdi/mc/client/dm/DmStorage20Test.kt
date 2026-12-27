package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.chunkcache.ClientRegionZstd
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import com.google.gson.Gson
import com.google.gson.JsonParser
import com.mojang.datafixers.DataFixer
import net.minecraft.SharedConstants
import net.minecraft.advancements.Advancement
import net.minecraft.advancements.AdvancementProgress
import net.minecraft.advancements.AdvancementRewards
import net.minecraft.advancements.Criterion
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtIo
import net.minecraft.resources.ResourceLocation
import net.minecraft.server.MinecraftServer
import net.minecraft.server.PlayerAdvancements
import net.minecraft.server.ServerAdvancementManager
import net.minecraft.server.level.ServerPlayer
import net.minecraft.server.players.PlayerList
import net.minecraft.stats.ServerStatsCounter
import net.minecraft.world.level.ChunkPos
import net.minecraft.world.level.chunk.storage.RegionFile
import net.minecraft.world.level.saveddata.SavedData
import net.minecraft.world.level.storage.loot.LootDataManager
import org.junit.jupiter.api.io.TempDir
import java.io.DataInputStream
import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import kotlin.random.Random
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DmStorage20Test {
    @TempDir
    lateinit var root: Path

    @Test
    fun externalZstdRegionSurvivesCaptureAndVanillaDeletion() {
        val key = SyncChunkKey("example:deep/caves", -33, -1)
        val pos = ChunkPos(key.chunkX, key.chunkZ)
        val (path, slot) = DmCheckpointKeepSet.slotsOf(key).single { "/region/" in it.first }
        val region = root.resolve(path)
        Files.createDirectories(region.parent)
        val tag = CompoundTag().apply {
            putInt("xPos", pos.x)
            putInt("zPos", pos.z)
            putString("Status", "minecraft:full")
            // Incompressible data forces the external stream after compression.
            put("ForgeCaps", CompoundTag().apply { putByteArray("example:payload", Random(42).nextBytes(1100 * 1024)) })
        }
        fun collect() = DmCapturedRegions().apply {
            collect(root, setOf(key), null, emptyMap(), mapOf(path to setOf(slot)), System.nanoTime() + 5_000_000_000L) {}
        }.changes.single()
        RegionFile(region, region.parent, ClientRegionZstd.version(), false).use { file ->
            file.getChunkDataOutputStream(pos).use { NbtIo.write(tag, it) }
            file.flush()
            val sidecar = region.parent.resolve("c.-33.-1.mcc")
            assertTrue(Files.isRegularFile(sidecar))
            val change = collect()
            assertEquals(DmRegionChunkKey(path, slot), change.key)
            assertEquals(tag, NbtIo.read(DataInputStream(checkNotNull(change.bytes).inputStream())))
            file.clear(pos)
            assertFalse(Files.exists(sidecar))
            assertEquals(DmCapturedRegions.Change(change.key, null), collect())
        }
    }

    @Test
    fun frozenSavedDataPreservesVanillaEnvelopeAndDataVersion() {
        SharedConstants.tryDetectVersion()
        val file = root.resolve("map_0.dat")
        val data = object : SavedData() {
            override fun save(tag: CompoundTag) = tag.apply { putString("name", "旧地图") }
        }
        data.setDirty()
        data.save(file.toFile())
        val saved = DmNbtIo.readCompressed(file, 8192)
        assertEquals(3465, saved.getInt("DataVersion"))
        assertEquals("旧地图", saved.getCompound("data").getString("name"))
        val frozen = DmFrozenWorldFiles()
        frozen.putNbt("data/map_0.dat", DmNbtBuffer().freeze(saved))
        saved.getCompound("data").putString("name", "新地图")
        assertContentEquals(Files.readAllBytes(file), frozen.forStaging().getValue("data/map_0.dat"))
    }

    @Test
    fun frozenPlayerJsonMatchesVanillaProgressAndStats() {
        SharedConstants.tryDetectVersion()
        val id = newCycle()
        val stats = root.resolve("stats.json")
        // With absent input and an empty manager, these vanilla constructors never access a server or player.
        val counter = ServerStatsCounter::class.java.getConstructor(MinecraftServer::class.java, File::class.java)
            .newInstance(null, stats.toFile())
        counter.save()
        val path = root.resolve("progress.json")
        val manager = ServerAdvancementManager::class.java.getConstructor(LootDataManager::class.java).newInstance(null)
        val player = PlayerAdvancements::class.java.getConstructor(
            DataFixer::class.java, PlayerList::class.java, ServerAdvancementManager::class.java,
            Path::class.java, ServerPlayer::class.java,
        ).newInstance(null, null, manager, path, null)
        val criteria = mapOf("first" to Criterion(), "second" to Criterion())
        val requirements = arrayOf(arrayOf("first"), arrayOf("second"))
        fun advancement(name: String) = Advancement(
            requireNotNull(ResourceLocation.tryParse("example:$name")), null, null,
            AdvancementRewards.EMPTY, criteria, requirements, false,
        )
        fun progress() = AdvancementProgress().apply { update(criteria, requirements) }
        val entries = linkedMapOf(
            advancement("partial") to progress().apply { grantProgress("first") },
            advancement("empty") to progress(),
            advancement("done") to progress().apply {
                grantProgress("first")
                grantProgress("second")
            },
        )
        val type = PlayerAdvancements::class.java
        val gson = type.getDeclaredField("GSON").apply { isAccessible = true }.get(null) as Gson
        @Suppress("UNCHECKED_CAST")
        val vanilla = type.getDeclaredField("progress").apply { isAccessible = true }
            .get(player) as MutableMap<Advancement, AdvancementProgress>
        vanilla.putAll(entries)
        player.save()
        val frozen = DmFrozenWorldFiles()
        frozen.putPlayerJson(id, Files.readString(stats), DmCapturePlatform.advancements(entries, gson))
        val payload = frozen.forStaging()
        val json = JsonParser.parseString(payload.getValue("advancements/$id.json").decodeToString()).asJsonObject
        assertEquals(JsonParser.parseString(Files.readString(path)), json)
        assertEquals(3465, json.get("DataVersion").asInt)
        assertFalse(json.has("example:empty"))
        val statsJson = JsonParser.parseString(payload.getValue("stats/$id.json").decodeToString()).asJsonObject
        assertEquals(3465, statsJson.get("DataVersion").asInt)
        assertEquals(JsonParser.parseString(Files.readString(stats)), statsJson)
    }
}
