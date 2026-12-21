package calebxzau.rdi.mc.client.dm.v3

import java.io.DataInputStream
import java.io.DataOutputStream
import java.util.Arrays
import java.util.UUID

internal val zeroId = UUID(0, 0)
internal class Version(val sequence: UInt, val cycle: UUID, digest: ByteArray) {
    private val hash = digest.copyOf()
    val digest get() = hash.copyOf()
    init {
        require(sequence > 0u && hash.size == 20)
        cycle.checkV7()
    }
    override fun equals(other: Any?) = other is Version && sequence == other.sequence &&
        cycle == other.cycle && hash.contentEquals(other.hash)
    override fun hashCode() = (sequence.hashCode() * 31 + cycle.hashCode()) * 31 + hash.contentHashCode()
}

private val reserved = Regex("""CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[1-9¹²³]""")
private val modDimension = Regex("""dimensions/[a-z0-9_.-]+/[a-z0-9_./-]+""")
private val pathOrder = Comparator<String> { a, b -> Arrays.compareUnsigned(a.encodeToByteArray(), b.encodeToByteArray()) }

private fun checkPath(path: String) {
    require(path.encodeToByteArray(throwOnInvalidSequence = true).size in 1..1024 && path.count { it == '/' } < 64)
    for (part in path.split('/')) {
        require(part.isNotEmpty() && part.last() !in ". " && part.none { it.isISOControl() || it in "\\:*?\"<>|" })
        require(!reserved.matches(part.substringBefore('.').trimEnd().uppercase())) { "Reserved path" }
    }
}

internal enum class Kind { Terrain, Entities, Poi, Raw, Nbt }
internal data class Group(val dimension: String, val x: Int, val z: Int, val folder: Int) : Comparable<Group> {
    init {
        require(folder in 0..2)
        Math.multiplyExact(x, 32)
        Math.multiplyExact(z, 32)
        if (dimension !in listOf("", "DIM-1", "DIM1")) {
            checkPath(dimension)
            require(modDimension.matches(dimension))
        }
    }
    override fun compareTo(other: Group) = compareValuesBy(this, other, Group::dimension, Group::x, Group::z, Group::folder)
}

internal data class ObjectRef(val hash: Long, val size: Int) {
    init { require(size in 0..MAX_ENTRY && (size > 0 || hash == rawHash(byteArrayOf()))) }
    constructor(raw: ByteArray) : this(rawHash(raw), raw.size)
    fun verify(raw: ByteArray, existing: ByteArray? = null) {
        require(raw.size == size && rawHash(raw) == hash) { "Object mismatch" }
        require(existing == null || existing.contentEquals(raw)) { "Same object key, different content" }
    }

    fun write(w: DataOutputStream, canonical: Boolean) {
        w.writeLong(java.lang.Long.reverseBytes(hash))
        w.number(size, canonical)
    }
}

private fun DataInputStream.obj() = ObjectRef(java.lang.Long.reverseBytes(readLong()), count(MAX_ENTRY))
internal data class Key(val kind: Kind, val obj: ObjectRef) {
    init { require(kind == Kind.Raw || obj.size > 0) }
}

internal sealed class Chunk(val op: Int) {
    data class Put(val obj: ObjectRef, val time: UInt) : Chunk(0) {
        init { require(obj.size > 0) }
    }
    data object Delete : Chunk(1)
    data class Meta(val time: UInt) : Chunk(2)
}
internal sealed class FileOp(val op: Int) {
    data class Raw(val obj: ObjectRef) : FileOp(0)
    data class Nbt(val obj: ObjectRef) : FileOp(1) {
        init { require(obj.size > 0) }
    }
    data object Dir : FileOp(2)
    data object Delete : FileOp(3)
    fun key(): Key? = when (this) {
        is Raw -> Key(Kind.Raw, obj)
        is Nbt -> Key(Kind.Nbt, obj)
        else -> null
    }
}

internal data class Records(
    val groups: Map<Group, Map<Int, Chunk>> = emptyMap(),
    val files: Map<String, FileOp> = emptyMap(),
) {
    fun entries(base: Records? = null) = sequence {
        for ((group, slots) in groups.toSortedMap()) {
            val kind = Kind.entries[group.folder]
            for ((slot, c) in slots.toSortedMap()) if (c is Chunk.Put) {
                val old = base?.groups?.get(group)?.get(slot) as? Chunk.Put
                yield(Key(kind, c.obj) to old?.let { Key(kind, it.obj) })
            }
        }
        for ((p, f) in files.toSortedMap(pathOrder)) {
            val key = f.key() ?: continue
            yield(key to base?.files?.get(p)?.key())
        }
    }

    fun validate(delta: Boolean) {
        require(groups.size <= 16384 && files.size.toLong() + groups.values.sumOf { it.size.toLong() } <= MAX_COUNT)
        for (slots in groups.values) {
            require(slots.size in 1..1024 && slots.all { (i, c) -> i in 0..1023 && (delta || c is Chunk.Put) })
        }
        val paths = HashMap<String, FileOp>()
        for ((path, f) in files) {
            checkPath(path)
            require(paths.put(path.lowercase(), f) == null && (delta || f != FileOp.Delete))
        }
        if (!delta) {
            for (p in paths.keys) for (i in p.indices) if (p[i] == '/') {
                val parent = paths[p.substring(0, i)]
                require(parent == null || parent == FileOp.Dir)
            }
            for (group in groups.keys) {
                val region = group.region().lowercase()
                for (i in region.indices) if (region[i] == '/') {
                    val parent = paths[region.substring(0, i)]
                    require(parent == null || parent == FileOp.Dir)
                }
            }
            require(entries().sumOf { it.first.obj.size.toLong() } <= MAX_WORLD)
        }
    }

    fun write(w: DataOutputStream, delta: Boolean, canonical: Boolean) = with(w) {
        validate(delta)
        number(groups.size, canonical)
        for ((group, slots) in groups.toSortedMap()) {
            val dim = group.dimension.encodeToByteArray()
            number(dim.size, canonical)
            write(dim)
            for (n in listOf(group.x, group.z)) if (canonical) le(n.toUInt()) else zig(n)
            writeByte(group.folder)
            number(slots.size, canonical)
            var last = 0
            for ((slot, c) in slots.toSortedMap()) {
                if (canonical) {
                    if (delta) writeByte(c.op)
                    writeShort(java.lang.Short.reverseBytes(slot.toShort()).toInt())
                } else {
                    val d = slot - last
                    number(if (delta) d * 4 + c.op else d)
                }
                last = slot
                when (c) {
                    is Chunk.Put -> {
                        c.obj.write(w, canonical)
                        le(c.time)
                    }
                    is Chunk.Meta -> le(c.time)
                    Chunk.Delete -> Unit
                }
            }
        }
        number(files.size, canonical)
        var prev = byteArrayOf()
        for ((path, f) in files.toSortedMap(pathOrder)) {
            val b = path.encodeToByteArray()
            if (canonical) {
                if (delta) writeByte(f.op)
                number(b.size, true)
                write(b)
            } else {
                val n = Arrays.mismatch(prev, b)
                number(n)
                blob(b.copyOfRange(n, b.size), 1024)
            }
            if (!canonical || !delta) writeByte(f.op)
            f.key()?.obj?.write(w, canonical)
            prev = b
        }
    }
}

private fun DataInputStream.records(delta: Boolean): Records {
    val groups = linkedMapOf<Group, Map<Int, Chunk>>()
    var left = MAX_COUNT
    var prevGroup: Group? = null
    repeat(count(16384)) {
        val group = Group(blob(1024).decodeToString(throwOnInvalidSequence = true), zig(), zig(), readUnsignedByte())
        prevGroup?.let { require(it < group) }
        prevGroup = group
        val slots = linkedMapOf<Int, Chunk>()
        val n = count(minOf(1024, left))
        require(n > 0)
        left -= n
        var slot = 0
        repeat(n) { i ->
            val tag = count(if (delta) 4095 else 1023)
            val d = if (delta) tag ushr 2 else tag
            slot += d
            require((i == 0 || d > 0) && slot < 1024)
            slots[slot] = when (if (delta) tag and 3 else 0) {
                0 -> Chunk.Put(obj(), le())
                1 -> Chunk.Delete
                2 -> Chunk.Meta(le())
                else -> error("Reserved chunk op")
            }
        }
        groups[group] = slots
    }
    val files = linkedMapOf<String, FileOp>()
    var prev = byteArrayOf()
    repeat(count(left)) {
        val n = count(prev.size)
        val b = prev.copyOf(n) + blob(1024 - n)
        require(Arrays.compareUnsigned(prev, b) < 0)
        prev = b
        val path = b.decodeToString(throwOnInvalidSequence = true)
        files[path] = when (readUnsignedByte()) {
            0 -> FileOp.Raw(obj())
            1 -> FileOp.Nbt(obj())
            2 -> FileOp.Dir
            3 -> FileOp.Delete
            else -> error("Invalid file op")
        }
    }
    end()
    return Records(groups, files).also { it.validate(delta) }
}

internal data class Manifest(val host: UUID, val sequence: UInt, val cycle: UUID, val records: Records) {
    init {
        cycle.checkV7()
        require(sequence > 0u)
        if (host == zeroId) require(sequence == 1u) else host.checkV7()
    }

    fun version() = Version(sequence, cycle, sha1 {
        writeBytes("RDI-DM-MANIFEST-V3\u0000")
        uuid(host)
        records.write(this, false, true)
    })

    fun encode() = encoded(MAX_MANIFEST) {
        writeBytes("DMMF\u0001")
        uuid(host)
        uint(sequence)
        uuid(cycle)
        records.write(this, false, false)
    }

    companion object {
        fun decode(bytes: ByteArray) = runCatching {
            require(bytes.size <= MAX_MANIFEST)
            with(DataInputStream(bytes.inputStream())) {
                require(readInt() == 0x444d4d46 && readUnsignedByte() == 1)
                Manifest(uuid(), uint(), uuid(), records(false))
            }
        }
    }
}

internal data class Delta(val host: UUID, val base: Version, val target: Version, val records: Records) {
    init {
        host.checkV7()
        require(base.sequence < target.sequence)
    }

    private fun write(w: DataOutputStream, canonical: Boolean) {
        w.uuid(host)
        w.version(base, canonical)
        w.version(target, canonical)
        records.write(w, true, canonical)
    }

    fun digest() = sha1 {
        writeBytes("RDI-DM-CHANGES-V3\u0000")
        this@Delta.write(this, true)
    }

    fun encode() = encoded(MAX_MANIFEST) {
        writeBytes("DMDL\u0001")
        this@Delta.write(this, false)
    }

    fun applyTo(original: Manifest) = runCatching {
        records.validate(true)
        require(host == original.host && base == original.version())
        val groups = original.records.groups.toMutableMap()
        for ((group, changes) in records.groups) {
            val slots = groups[group].orEmpty().toMutableMap()
            for ((slot, c) in changes) when (c) {
                Chunk.Delete -> require(slots.remove(slot) != null)
                is Chunk.Meta -> slots[slot] = (slots[slot] as Chunk.Put).copy(time = c.time)
                is Chunk.Put -> slots[slot] = c
            }
            if (slots.isEmpty()) groups.remove(group) else groups[group] = slots
        }
        val files = original.records.files.toMutableMap()
        for ((p, f) in records.files) {
            if (f == FileOp.Delete) require(files.remove(p) != null) else files[p] = f
        }
        Manifest(host, target.sequence, target.cycle, Records(groups, files)).also { require(it.version() == target) }
    }

    companion object {
        fun decode(bytes: ByteArray) = runCatching {
            require(bytes.size <= MAX_MANIFEST)
            with(DataInputStream(bytes.inputStream())) {
                require(readInt() == 0x444d444c && readUnsignedByte() == 1)
                Delta(uuid(), version(), version(), records(true))
            }
        }
    }
}
