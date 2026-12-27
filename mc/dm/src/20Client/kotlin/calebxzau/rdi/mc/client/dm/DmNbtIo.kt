package calebxzau.rdi.mc.client.dm

import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtAccounter
import net.minecraft.nbt.NbtIo
import java.io.DataInput
import java.io.DataInputStream
import java.nio.file.Files
import java.nio.file.Path
import java.util.zip.GZIPInputStream

internal object DmNbtIo {
    fun read(input: DataInput, maxBytes: Long): CompoundTag = NbtIo.read(input, NbtAccounter(maxBytes))

    // The 1.20.1 compressed overloads use an unlimited accounter.
    fun readCompressed(path: Path, maxBytes: Long): CompoundTag = Files.newInputStream(path).use { input ->
        DataInputStream(GZIPInputStream(input).buffered()).use { read(it, maxBytes) }
    }

    fun writeCompressed(tag: CompoundTag, path: Path) = NbtIo.writeCompressed(tag, path.toFile())
}
