package calebxzau.rdi.mc.client.dm

import it.unimi.dsi.fastutil.io.FastByteArrayOutputStream
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtIo
import java.io.DataOutputStream
import java.nio.file.Path
import java.util.concurrent.ConcurrentHashMap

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
