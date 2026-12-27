package calebxzau.rdi.mc.client.dm

import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtAccounter
import net.minecraft.nbt.NbtIo
import java.io.DataInput
import java.nio.file.Path

internal object DmNbtIo {
    fun read(input: DataInput, maxBytes: Long): CompoundTag = NbtIo.read(input, NbtAccounter.create(maxBytes))

    fun readCompressed(path: Path, maxBytes: Long): CompoundTag = NbtIo.readCompressed(path, NbtAccounter.create(maxBytes))

    fun writeCompressed(tag: CompoundTag, path: Path) = NbtIo.writeCompressed(tag, path)
}
