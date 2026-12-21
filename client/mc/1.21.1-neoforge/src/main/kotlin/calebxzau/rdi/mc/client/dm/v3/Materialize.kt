package calebxzau.rdi.mc.client.dm.v3

import java.io.RandomAccessFile
import java.nio.file.Files
import java.nio.file.Path
import java.util.zip.GZIPOutputStream

private val folders = listOf("region", "entities", "poi")
internal fun Group.region(): String = listOf(dimension, folders[folder], "r.$x.$z.mca").filter(String::isNotEmpty).joinToString("/")
internal fun groupOf(region: String): Group {
    val path = region.substringBeforeLast('/')
    val pieces = region.substringAfterLast('/').split('.')
    return Group(path.substringBeforeLast('/', ""), pieces[1].toInt(), pieces[2].toInt(), folders.indexOf(path.substringAfterLast('/')))
}

/** Write only to an empty, private directory. No stale external chunk survives. */
internal fun materialize(m: Manifest, world: Path, store: FileObjects, overlay: FileObjects? = null, active: () -> Unit = {}) {
    Files.createDirectory(world)
    fun source(k: Key) = overlay?.takeIf { it.exists(k) } ?: store
    for ((name, file) in m.records.files) {
        active()
        val path = world.resolve(name)
        require(path.normalize().startsWith(world) && name.lowercase() !in setOf("session.lock", "rdi/host.json"))
        require(!name.endsWith(".mca", true) && !name.endsWith(".mcc", true))
        Files.createDirectories(path.parent)
        when (file) {
            is FileOp.Dir -> Files.createDirectories(path)
            is FileOp.Raw -> file.key()!!.let { Files.write(path, source(it).get(it)) }
            is FileOp.Nbt -> file.key()!!.let { k ->
                GZIPOutputStream(Files.newOutputStream(path)).use { it.write(source(k).get(k)) }
            }
            FileOp.Delete -> error("清单中存在删除操作")
        }
    }
    for ((g, slots) in m.records.groups) {
        val path = world.resolve(g.region())
        Files.createDirectories(path.parent)
        RandomAccessFile(path.toFile(), "rw").use { out ->
            var sector = 2
            for ((slot, entry) in slots.toSortedMap()) {
                active()
                val put = entry as Chunk.Put
                val k = Key(Kind.entries[g.folder], put.obj)
                val frame = source(k).payload(k)
                checked(k, unpackFull(frame, k.obj.size))
                val sectors = (5 + frame.size + 4095) / 4096
                val external = sectors >= 256
                val count = if (external) 1 else sectors
                require(sector <= 0xffffff)
                out.seek(slot * 4L)
                out.writeInt((sector shl 8) or count)
                out.seek(4096 + slot * 4L)
                out.writeInt(put.time.toInt())
                out.seek(sector * 4096L)
                if (external) {
                    Files.write(path.resolveSibling("c.${g.x * 32 + slot % 32}.${g.z * 32 + slot / 32}.mcc"), frame)
                    out.writeInt(1)
                    out.writeByte(136)
                } else {
                    out.writeInt(frame.size + 1)
                    out.writeByte(8)
                    out.write(frame)
                }
                sector += count
            }
            out.setLength(sector * 4096L)
        }
    }
}
