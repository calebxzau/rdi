package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.rawHash
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import net.minecraft.nbt.CompoundTag
import java.nio.file.Path
import java.util.Optional
import java.util.concurrent.CompletableFuture

data class DmRegionChunkKey(val region: String, val index: Int)

/** Raw NBT for the selected columns. An absent value clears the corresponding manifest slot. */
internal class DmCapturedRegions {
    private val terrain = DmTerrainHash()
    private val buffer = DmNbtBuffer()
    val hashes = HashMap<DmRegionChunkKey, Long>()
    data class Change(val key: DmRegionChunkKey, val bytes: ByteArray?)
    val changes = ArrayList<Change>()

    fun collect(
        root: Path,
        keep: Set<SyncChunkKey>,
        tick: DmTickCapture?,
        confirmed: Map<DmRegionChunkKey, Long>,
        remote: Map<String, Set<Int>>,
        deadline: Long,
        finalHealth: DmSaveHealthTracker? = null,
        checkActive: () -> Unit,
    ) {
        val plans = tick?.batch?.plans?.associateBy { it.column }
        val reads = tick?.reads ?: DmCheckpointReads()
        fun await(future: CompletableFuture<Optional<CompoundTag>>?, region: String): CompoundTag? =
            future?.let { DmSnapshotMemoryHelpers.awaitOptional(it, deadline - System.nanoTime(), region).getOrThrow().orElse(null) }

        for (column in keep) {
            val x = column.chunkX
            val z = column.chunkZ
            val plan = plans?.getValue(DmSnapshotArchive.Column(column.dimensionId, x, z))
            for ((region, slot) in DmCheckpointKeepSet.slotsOf(column)) {
                checkActive()
                val key = DmRegionChunkKey(region, slot)
                val present = remote[region]?.contains(slot) == true
                if (tick != null && key in tick.reused) {
                    check(present) { "已确认区块在远端缺失 $key" }
                    hashes[key] = confirmed.getValue(key)
                    continue
                }
                val kind = region.substringBeforeLast('/').substringAfterLast('/')
                val memory = when (kind) {
                    "region" -> plan?.terrainBytes
                    "entities" -> plan?.entityBytes
                    else -> null
                }
                val raw = memory ?: run {
                    val tag = when {
                        plan == null -> reads.read(root.resolve(region).parent, key, x, z)
                        kind == "region" -> await(plan.terrainRead, region)
                        kind == "entities" -> await(plan.entitiesRead, region)
                        else -> checkpointPoi(plan, await(plan.poiRead, region))
                    }
                    val empty = kind == "entities" && (tick?.emptyEntities?.contains(key)
                        ?: finalHealth?.knownEmpty(SaveKey.Chunk(region, slot)) ?: false)
                    reads.verify(key, present, confirmed, empty)
                    if (tag != null && kind == "region") {
                        require(tag.contains("xPos", 3) && tag.contains("zPos", 3) && tag.getInt("xPos") == x && tag.getInt("zPos") == z)
                    }
                    if (tag != null && kind == "entities") require(tag.getIntArray("Position").contentEquals(intArrayOf(x, z)))
                    tag?.let(buffer::freeze)
                }
                if (raw == null) {
                    if (present) changes += Change(key, null)
                    continue
                }
                val hash = if (kind == "region") terrain.semantic(raw) else rawHash(raw)
                hashes[key] = hash
                if (present && confirmed[key] == hash) continue
                changes += Change(key, raw)
            }
        }
        remote.forEach { (region, slots) ->
            if (DmCheckpointKeepSet.isChunkRegion(region)) slots.forEach { index ->
                if (!DmCheckpointKeepSet.keeps(keep, region, index)) {
                    changes += Change(DmRegionChunkKey(region, index), null)
                }
            }
        }
    }

    // Vanilla can leave a newly opened POI region at zero bytes. Do not invent a record for
    // empty in-memory sections, but always merge an actual disk tag to retain mod fields.
    internal fun checkpointPoi(plan: DmSnapshotMemoryCapture.Plan, disk: CompoundTag?): CompoundTag? {
        if (disk == null && plan.poiOverlays.all { it.knownEmpty }) return null
        return plan.mergePoi(disk)
    }
}
