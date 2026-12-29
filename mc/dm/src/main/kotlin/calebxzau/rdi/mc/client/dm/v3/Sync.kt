package calebxzau.rdi.mc.client.dm.v3

import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.util.UUID

internal enum class Mode { Prefetch, Takeover }
internal enum class Cache { Empty, Ready, Repair }

internal data class SyncRequest(val mode: Mode, val cache: Cache, val candidate: UUID, val base: Version? = null) {
    init { require((cache == Cache.Ready) == (base != null)) }
    fun encode() = encoded(60) {
        writeByte(1)
        writeByte(mode.ordinal)
        writeByte(cache.ordinal)
        uuid(candidate)
        base?.let { version(it) }
    }
    companion object {
        fun decode(bytes: ByteArray) = runCatching {
            with(DataInputStream(bytes.inputStream())) {
                require(readUnsignedByte() == 1)
                val mode = Mode.entries[readUnsignedByte()]
                val state = Cache.entries[readUnsignedByte()]
                SyncRequest(mode, state, uuid(), if (state == Cache.Ready) version() else null).also { end() }
            }
        }
    }
}

internal data class Entries(val target: Version, val indices: List<Int>) {
    fun encode() = encoded(1024) {
        require(indices.size in 1..256)
        writeByte(1)
        version(target)
        number(indices.size)
        var prev = 0
        indices.forEachIndexed { i, index ->
            require(index in 0..<MAX_COUNT && (i == 0 || index > prev))
            number(index - prev)
            prev = index
        }
    }

    private fun keys(m: Manifest): List<Key> {
        encode()
        m.host.checkV7()
        require(m.version() == target)
        val all = m.records.entries().map { it.first }.toList()
        var total = 0
        return indices.map {
            val k = all[it]
            total += k.obj.size
            require(k.obj.size > 0 && total <= MAX_ENTRY)
            k
        }
    }

    fun respond(out: OutputStream, m: Manifest, source: Lookup) = runCatching {
        val w = DataOutputStream(out)
        val keys = keys(m)
        w.writeByte(1)
        keys.forEachIndexed { i, k ->
            val (codec, data) = full(k, checked(k, source(k)))
            w.number(indices[i])
            w.writeByte(codec)
            w.blob(data, MAX_ENTRY)
        }
    }

    fun receive(input: InputStream, m: Manifest, stage: Stage) =
        receiveFrames(input, m) { key, raw, _ -> stage(key, raw) }

    fun receiveFrames(input: InputStream, m: Manifest, stage: FrameStage) = runCatching {
        val r = DataInputStream(input)
        require(r.readUnsignedByte() == 1)
        keys(m).forEachIndexed { i, k ->
            require(r.count(MAX_COUNT) == indices[i])
            var independent: ByteArray? = null
            val raw = when (r.readUnsignedByte()) {
                0 -> r.blob(k.obj.size)
                1 -> {
                    val frame = r.blob(MAX_ENTRY)
                    if (k.kind != Kind.Raw) independent = frame
                    unpackFull(frame, k.obj.size)
                }
                else -> error("Invalid entry codec")
            }
            stage(k, checked(k, raw), independent)
        }
        r.end()
    }

    companion object {
        fun decode(bytes: ByteArray) = runCatching {
            with(DataInputStream(bytes.inputStream())) {
                require(readUnsignedByte() == 1)
                val v = version()
                val n = count(256)
                require(n > 0)
                var prev = 0
                val indices = List(n) { i ->
                    val d = count(MAX_COUNT - 1)
                    prev += d
                    require(prev < MAX_COUNT && (i == 0 || d != 0))
                    prev
                }
                end()
                Entries(v, indices)
            }
        }
    }
}

internal sealed class Reply(val code: Int, val target: Version?) {
    data object Current : Reply(0, null)
    class Patch(version: Version, val count: Int) : Reply(1, version) {
        init { require(count in 1..64) }
    }
    class ManifestBody(version: Version) : Reply(2, version)
    class World(version: Version) : Reply(3, version)

    fun write(w: DataOutputStream, poll: Int) {
        require(poll in 0..65535)
        w.writeByte(1)
        w.writeByte(code)
        w.writeShort(java.lang.Short.reverseBytes(poll.toShort()).toInt())
        target?.let { w.version(it) }
        if (this is Patch) w.number(count)
    }

    companion object {
        fun read(r: DataInputStream) = runCatching {
            require(r.readUnsignedByte() == 1)
            val code = r.readUnsignedByte()
            val poll = java.lang.Short.reverseBytes(r.readShort()).toInt() and 65535
            val reply = when (code) {
                0 -> Current.also { r.end() }
                1 -> Patch(r.version(), r.count(64))
                2 -> ManifestBody(r.version())
                3 -> World(r.version())
                else -> error("Invalid response")
            }
            reply to poll
        }
    }
}

internal fun readManifestBody(r: DataInputStream, target: Version) = runCatching {
    val m = Manifest.decode(unpack(r.blob(MAX_PACKED))).getOrThrow()
    m.host.checkV7()
    require(m.version() == target)
    r.end()
    m
}

internal fun readPatchChain(r: DataInputStream, target: Version, count: Int, base: Manifest,
                            apply: (Manifest, ByteArray) -> Manifest) = runCatching {
    require(count in 1..64)
    var left = MAX_HISTORY
    var m = base
    repeat(count) {
        val segment = r.blob(left)
        left -= segment.size
        val next = apply(m, segment)
        require(next.host == m.host && next.sequence > m.sequence)
        m = next
    }
    r.end()
    require(m.version() == target)
    m
}
