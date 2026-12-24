package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtAccounter
import net.minecraft.nbt.NbtIo
import net.minecraft.world.level.chunk.storage.RegionFileVersion
import java.io.DataInputStream
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.Path

object DmSnapshotArchive {
    private const val SECTOR_BYTES = 4096L
    private const val HEADER_BYTES = 8192L
    private const val MAX_RECORD_BYTES = 64L * 1024L * 1024L
    data class Column(val dimensionId: String, val chunkX: Int, val chunkZ: Int)

    fun columns(chunks: Collection<SyncChunkKey>): List<Column> = chunks
        .map { Column(it.dimensionId, it.chunkX, it.chunkZ) }
        .distinct()
        .sortedWith(compareBy<Column> { it.dimensionId }.thenBy { it.chunkX }.thenBy { it.chunkZ })

    fun readRecord(directory: Path, x: Int, z: Int): Result<CompoundTag?> = readRecord(directory, x, z, null)

    internal fun readRecord(directory: Path, x: Int, z: Int, onEmptyRegion: (() -> Unit)?): Result<CompoundTag?> = runCatching {
        readRecordInternal(directory, x, z, onEmptyRegion)
    }.fold(
        onSuccess = { Result.success(it) },
        onFailure = { Result.failure(IllegalStateException("Failed to read chunk ($x,$z): ${it.message}", it)) },
    )

    private fun readRecordInternal(directory: Path, x: Int, z: Int, onEmptyRegion: (() -> Unit)?): CompoundTag? {
        val regionX = Math.floorDiv(x, 32)
        val regionZ = Math.floorDiv(z, 32)
        val localX = Math.floorMod(x, 32)
        val localZ = Math.floorMod(z, 32)
        val region = directory.resolve("r.$regionX.$regionZ.mca")
        if (Files.notExists(region, LinkOption.NOFOLLOW_LINKS)) return null
        require(Files.isRegularFile(region, LinkOption.NOFOLLOW_LINKS)) { "Anvil region is not a regular file: $region" }

        RandomAccessFile(region.toFile(), "r").use { file ->
            val fileLength = file.length()
            // RegionFile opens with CREATE even for reads. Only its first write creates the header.
            if (fileLength == 0L && onEmptyRegion != null) {
                check(Files.notExists(directory.resolve("c.$x.$z.mcc"), LinkOption.NOFOLLOW_LINKS)) {
                    "Cannot confirm an empty Anvil region with an external record"
                }
                onEmptyRegion()
                return null
            }
            if (fileLength < HEADER_BYTES) throw IOException("Anvil header is truncated")
            file.seek((localX + localZ * 32L) * 4L)
            val location = file.readInt()
            if (location == 0) return null
            val sectorOffset = (location ushr 8).toLong()
            val sectorCount = location and 0xff
            if (sectorOffset < 2L || sectorCount <= 0) throw IOException("Invalid Anvil location entry")
            val recordStart = Math.multiplyExact(sectorOffset, SECTOR_BYTES)
            val allocatedPayload = sectorCount * SECTOR_BYTES - 4L
            if (recordStart < 0L || Math.addExact(recordStart, 5L) > fileLength) {
                throw IOException("Anvil record header is truncated")
            }

            file.seek(recordStart)
            val length = file.readInt()
            val versionByte = file.readUnsignedByte()
            if (length <= 0 || length.toLong() > allocatedPayload) throw IOException("Invalid Anvil record length: $length")
            val recordEnd = Math.addExact(recordStart, Math.addExact(4L, length.toLong()))
            if (recordEnd > fileLength) throw IOException("Anvil record payload is truncated")
            if ((versionByte and 0x80) != 0) {
                if (length != 1) throw IOException("External Anvil record must have length 1")
                val sidecar = directory.resolve("c.$x.$z.mcc")
                require(Files.isRegularFile(sidecar, LinkOption.NOFOLLOW_LINKS)) {
                    "External Anvil record is missing sidecar: $sidecar"
                }
                require(Files.size(sidecar) <= MAX_RECORD_BYTES) { "Compressed record exceeds 64 MiB" }
                return Files.newInputStream(sidecar).use { input ->
                    decode(input, versionByte and 0x7f)
                }
            }
            if (length <= 1) throw IOException("Invalid Anvil record length: $length")
            val compressionId = versionByte and 0x7f
            val compressedLength = length - 1
            if (compressedLength.toLong() > MAX_RECORD_BYTES) throw IOException("Compressed record exceeds 64 MiB")
            val bytes = ByteArray(compressedLength)
            file.readFully(bytes)
            return decode(bytes.inputStream(), compressionId)
        }
    }

    private fun decode(input: InputStream, compressionId: Int): CompoundTag {
        if (compressionId == 127) throw IOException("Custom Anvil compression is unsupported")
        val version = RegionFileVersion.fromId(compressionId)
            ?: throw IOException("Unknown Anvil compression version: $compressionId")
        val compressed = LimitedInputStream(input, MAX_RECORD_BYTES)
        val decompressed = version.wrap(compressed)
        val bounded = LimitedInputStream(decompressed, MAX_RECORD_BYTES)
        return decompressed.use {
            DataInputStream(bounded).use { data ->
                val tag = NbtIo.read(data, NbtAccounter.create(MAX_RECORD_BYTES))
                if (data.read() != -1) throw IOException("NBT record contains trailing bytes")
                tag
            }
        }
    }

    private class LimitedInputStream(
        private val delegate: InputStream,
        private val limit: Long,
    ) : InputStream() {
        private var count = 0L

        override fun read(): Int {
            if (count >= limit) throw IOException("Stream exceeds ${limit} bytes")
            val value = delegate.read()
            if (value >= 0) count++
            return value
        }

        override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            if (length == 0) return 0
            if (count >= limit) throw IOException("Stream exceeds ${limit} bytes")
            val allowed = minOf(length.toLong(), limit - count).toInt()
            val read = delegate.read(buffer, offset, allowed)
            if (read > 0) count += read
            return read
        }

        override fun close() = delegate.close()
    }
}
