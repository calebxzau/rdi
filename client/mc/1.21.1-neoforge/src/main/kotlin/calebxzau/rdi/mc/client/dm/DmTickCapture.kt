package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.mixin.AccessorDmAdvancements
import calebxzau.rdi.mc.client.mixin.AccessorDmStats
import calebxzau.rdi.mc.client.mixin.AccessorDmWorker
import calebxzau.rdi.mc.client.mixin.AccessorIOUtilities
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import com.mojang.datafixers.util.Either
import com.mojang.serialization.JsonOps
import it.unimi.dsi.fastutil.io.FastByteArrayOutputStream
import net.minecraft.client.server.IntegratedServer
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtIo
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.inventory.*
import net.neoforged.neoforge.common.CommonHooks
import net.neoforged.neoforge.common.NeoForge
import net.neoforged.neoforge.event.EventHooks
import net.neoforged.neoforge.event.level.LevelEvent
import net.neoforged.neoforge.items.SlotItemHandler
import java.io.DataOutputStream
import java.nio.file.Path
import java.util.Optional
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executor

sealed interface ChunkReadResult {
    data class Present(val tag: CompoundTag) : ChunkReadResult
    data object Absent : ChunkReadResult
    data class Corrupt(val cause: Throwable) : ChunkReadResult

    fun requireReadable(): CompoundTag? = when (this) {
        is Present -> tag
        Absent -> null
        is Corrupt -> throw IllegalStateException("区块损坏，已中止本轮同步", cause)
    }

    companion object {
        fun read(directory: Path, x: Int, z: Int): ChunkReadResult = read(directory, x, z, null)

        internal fun read(directory: Path, x: Int, z: Int, onEmptyRegion: (() -> Unit)?): ChunkReadResult =
            DmSnapshotArchive.readRecord(directory, x, z, onEmptyRegion).fold({ it?.let(::Present) ?: Absent }, ::Corrupt)
    }
}

/** FIFO reads may finish before the worker fetches the master's current region tables. */
internal class DmCheckpointReads {
    private val emptyFiles = ConcurrentHashMap.newKeySet<DmRegionChunkKey>()

    fun read(directory: Path, key: DmRegionChunkKey, x: Int, z: Int): CompoundTag? =
        ChunkReadResult.read(directory, x, z) { emptyFiles.add(key) }.requireReadable()

    /** A zero-byte file alone cannot justify dropping a known record. Only vanilla can confirm an empty entity column. */
    fun verify(key: DmRegionChunkKey, present: Boolean, confirmed: Map<DmRegionChunkKey, Long>, knownEmpty: Boolean = false) {
        check(knownEmpty || key !in emptyFiles || (!present && key !in confirmed)) {
            "区域文件为空但已有同步记录，已中止本轮同步：$key"
        }
    }
}

/** One owner per buffer. Even after growth or reset the returned arrays are independent. */
class DmNbtBuffer {
    private val bytes = FastByteArrayOutputStream(128 * 1024)
    private val output = DataOutputStream(bytes)

    fun freeze(tag: CompoundTag): ByteArray {
        bytes.reset()
        NbtIo.write(tag, output)
        return bytes.array.copyOf(bytes.length)
    }
}

internal data class DmConfirmedColumns(
    val cutoff: Long = 0,
    val hashes: Map<DmRegionChunkKey, Long> = emptyMap(),
    private val disk: Set<DmRegionChunkKey> = emptySet(),
) {
    // An in-memory entity snapshot can become empty without a vanilla disk write.
    fun reusable(key: DmRegionChunkKey, lastWrite: Long) =
        lastWrite <= cutoff && key in disk && key in hashes
}

internal class DmTickCapture private constructor(
    private val session: DmStrictCaptureGuard.Session,
    val timestamp: Int,
    private val confirmed: DmConfirmedColumns?,
) {
    private val nbt = DmNbtBuffer()
    val emptyEntities = mutableSetOf<DmRegionChunkKey>()
    val disk = mutableSetOf<DmRegionChunkKey>()
    val reused = mutableSetOf<DmRegionChunkKey>()
    val reads = DmCheckpointReads()
    private val files = DmFrozenWorldFiles()
    lateinit var batch: DmSnapshotMemoryCapture.Batch
        private set
    lateinit var tasks: CompletableFuture<Void>
        private set
    var cutoff = 0L
        private set

    fun checkFiles() = session.health.checkFiles(cutoff, files.paths)

    fun filesForStaging(): Map<String, ByteArray> = files.forStaging()

    // The mailbox may run foreground reads before a queued background write.
    fun read(worker: Any, column: DmSnapshotArchive.Column, kind: String, allowReuse: Boolean = true): CompletableFuture<Optional<CompoundTag>> {
        val key = SyncChunkKey(column.dimensionId, column.chunkX, column.chunkZ)
        val (region, slot) = DmCheckpointKeepSet.slotsOf(key).single { it.first.substringBeforeLast('/').substringAfterLast('/') == kind }
        val saveKey = SaveKey.Chunk(region, slot)
        val lastWrite = session.health.checked(saveKey, session.health.cutoff())
        val address = DmRegionChunkKey(region, slot)
        if (kind == "entities" && session.health.knownEmpty(saveKey)) emptyEntities += address
        if (allowReuse) disk += address
        if (allowReuse && confirmed?.reusable(address, lastWrite) == true) {
            reused += address
            return CompletableFuture.completedFuture(Optional.empty())
        }
        val directory = session.root.resolve(region).parent
        return (worker as AccessorDmWorker).`rdi$submit` {
            try {
                check(!worker.`rdi$pendingWrites`().containsKey(net.minecraft.world.level.ChunkPos(column.chunkX, column.chunkZ))) {
                    "区块仍在写入，推迟本轮同步：$address"
                }
                Either.left(Optional.ofNullable(reads.read(directory, address, column.chunkX, column.chunkZ)))
            } catch (e: Exception) {
                Either.right(e)
            }
        }
    }

    private fun freezeWorld(server: IntegratedServer) {
        val world = server.worldData
        world.overworldData().setWorldBorder(server.overworld().worldBorder.createSettings())
        world.setCustomBossEvents(server.customBossEvents.save(server.registryAccess()))
        server.allLevels.forEach { level -> level.dragonFight?.let { world.setEndDragonFightData(it.saveData()) } }
        val root = CompoundTag()
        root.put("Data", world.createTag(server.registryAccess(), null).apply { remove("Player") })
        CommonHooks.writeAdditionalLevelSaveData(world, root)
        files.putNbt("level.dat", nbt.freeze(root))
        server.playerList.players.forEach { player ->
            files.putNbt("playerdata/${player.stringUUID}.dat", nbt.freeze(player.saveWithoutId(CompoundTag())))
            // Match ServerStatsCounter.save and PlayerAdvancements.save without touching the live files.
            val stats = (player.stats as AccessorDmStats).`rdi$toJson`()
            val advancements = player.advancements as AccessorDmAdvancements
            val progress = advancements.`rdi$codec`().encodeStart(JsonOps.INSTANCE, advancements.`rdi$asData`()).getOrThrow()
            files.putPlayerJson(player.uuid, stats, AccessorDmAdvancements.`rdi$gson`().toJson(progress))
            EventHooks.firePlayerSavingEvent(player, session.root.resolve("playerdata").toFile(), player.stringUUID)
        }
        server.allLevels.forEach { level ->
            level.dataStorage.save()
            NeoForge.EVENT_BUS.post(LevelEvent.Save(level))
        }
    }

    companion object {
        private val active = ThreadLocal<DmTickCapture>()

        /** Runs once without a server, registries, save events or any live game objects. */
        fun preload() {
            DmSnapshotMemoryCapture.preload()
            val buffer = DmNbtBuffer()
            val bytes = buffer.freeze(CompoundTag().apply { putInt("value", 1) })
            buffer.freeze(CompoundTag().apply { put("palette", DmPaletteTag(bytes)) })
            DmFrozenWorldFiles().putNbt("level.dat", bytes)
        }

        @JvmStatic fun freezeSavedData(path: Path, copied: CompoundTag) {
            val capture = active.get() ?: return
            val relative = capture.session.relative(path) ?: return
            capture.files.putNbt(relative, capture.nbt.freeze(copied))
        }

        fun temporarySlotReason(player: ServerPlayer): String? {
            val menu = player.containerMenu
            if (!menu.carried.isEmpty) return "光标携带物品"
            if (!player.inventoryMenu.craftSlots.isEmpty) return "背包合成栏有物品"
            val (inputs, name) = when (menu) {
                is AnvilMenu -> menu.resultSlot to "铁砧"
                is SmithingMenu -> menu.resultSlot to "锻造台"
                is ItemCombinerMenu -> menu.resultSlot to "合成界面"
                is EnchantmentMenu -> 2 to "附魔台"
                is GrindstoneMenu -> 2 to "砂轮"
                is CartographyTableMenu -> 2 to "制图台"
                is MerchantMenu -> 2 to "交易界面"
                is LoomMenu -> 3 to "织布机"
                is StonecutterMenu -> 1 to "切石机"
                is BeaconMenu -> 1 to "信标"
                else -> 0 to "合成界面"
            }
            for ((index, slot) in menu.slots.withIndex()) {
                if (slot is SlotItemHandler || (index >= inputs && slot.container !is TransientCraftingContainer)) continue
                if (slot.hasItem()) return "${name}输入栏有物品"
            }
            return null
        }

        fun capture(
            server: IntegratedServer,
            columns: List<DmSnapshotArchive.Column>,
            executor: Executor,
            confirmed: DmConfirmedColumns? = null,
            terrainCache: DmTerrainCache? = null,
        ): DmTickCapture {
            check(server.isSameThread)
            DmSnapshotMemoryCapture.preflight(server, columns)
            val session = checkNotNull(DmStrictCaptureGuard.session(server))
            val tick = DmTickCapture(session, (System.currentTimeMillis() / 1000).toInt(), confirmed)
            DmStrictCaptureGuard.capture(session).use {
                active.set(tick)
                try {
                    tick.freezeWorld(server)
                    tick.batch = DmSnapshotMemoryCapture.capture(server, columns, { false }, executor, tick, terrainCache)
                    tick.tasks = AccessorIOUtilities.`rdi$getSaveDataTasks`()
                    tick.cutoff = session.health.cutoff()
                } finally {
                    active.remove()
                }
            }
            return tick
        }
    }
}
