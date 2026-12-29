package calebxzau.rdi.mc.client.dm.v3

import com.github.luben.zstd.ZstdInputStreamNoFinalizer
import com.github.luben.zstd.ZstdOutputStreamNoFinalizer
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.FilterInputStream
import java.io.FilterOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.security.DigestInputStream
import java.security.DigestOutputStream
import java.security.MessageDigest
import java.util.UUID

internal typealias Lookup = (Key) -> ByteArray
internal typealias Stage = (Key, ByteArray) -> Unit
internal typealias FrameStage = (Key, ByteArray, ByteArray?) -> Unit

internal fun unpackFull(frame: ByteArray, size: Int): ByteArray {
    require(frame.size >= 5 && frame[4].toInt() and 4 != 0) { "L7 frame checksum required" }
    return unpack(frame, size)
}

internal fun checked(key: Key, bytes: ByteArray): ByteArray {
    key.obj.verify(bytes)
    return bytes
}

internal fun full(key: Key, raw: ByteArray): Pair<Int, ByteArray> {
    if (raw.isEmpty()) return 0 to raw
    val b = pack(raw, 7, max = MAX_ENTRY + (1 shl 20))
    return if (b.size > MAX_ENTRY || (key.kind == Kind.Raw && b.size >= raw.size)) 0 to raw else 1 to b
}

private fun json(bytes: ByteArray, initial: Boolean) {
    require(bytes.size <= MAX_PACKED)
    if (!initial && bytes.isEmpty()) return
    val obj = Json.parseToJsonElement(bytes.decodeToString(throwOnInvalidSequence = true)).jsonObject
    if (!initial) return
    fun string(field: String): String = obj.getValue(field).jsonPrimitive.also { require(it.isString) }.content
    fun id(field: String): UUID {
        val s = string(field)
        return UUID.fromString(s).also { require(it.toString().equals(s, ignoreCase = true)) }
    }
    id("createRequestId").checkV7()
    id("modpackId")
    id("hostPlayerId")
    string("name")
    string("packVer")
    require(obj["modFingerprint"] is JsonObject)
    val time = obj.getValue("capturedAtMs").jsonPrimitive
    require(!time.isString && time.content.toULongOrNull() != null)
}

private class LimitedInput(input: InputStream, private var left: Long) : FilterInputStream(input) {
    override fun read(): Int {
        val b = super.read()
        if (b >= 0) require(--left >= 0) { "Stream limit" }
        return b
    }
    override fun read(b: ByteArray, off: Int, len: Int): Int {
        val n = super.read(b, off, minOf(len.toLong(), left + 1).toInt())
        if (n > 0) {
            left -= n
            require(left >= 0) { "Stream limit" }
        }
        return n
    }
}

internal enum class StreamType { Initial, Upload, Patch }
internal data class UploadInfo(val session: UUID, val player: UUID, val capturedAt: ULong, val mods: ByteArray)
internal sealed class Envelope {
    class Initial(val meta: ByteArray, val manifest: Manifest) : Envelope() {
        init {
            require(manifest.host == zeroId)
            json(meta, true)
        }
    }
    class Upload(val info: UploadInfo, val delta: Delta) : Envelope() {
        var usesDictionary = false

        init {
            require(delta.target.sequence - delta.base.sequence == 1u)
            json(info.mods, false)
        }
    }
    class Patch(val delta: Delta) : Envelope()

    private fun records(base: Manifest?): Records {
        val delta = when (this) {
            is Initial -> {
                require(base == null)
                return manifest.records
            }
            is Upload -> delta
            is Patch -> delta
        }
        delta.applyTo(requireNotNull(base)).getOrThrow()
        return delta.records
    }

    private fun writeHeader(w: DataOutputStream) {
        val d = when (this) {
            is Initial -> {
                w.writeBytes("DMIN\u0001")
                w.blob(meta, MAX_PACKED)
                w.blob(pack(manifest.encode(), 3), MAX_PACKED)
                return
            }
            is Upload -> {
                w.writeBytes("DMUP\u0001")
                w.uuid(delta.host)
                w.uuid(info.session)
                w.uuid(info.player)
                w.writeLong(java.lang.Long.reverseBytes(info.capturedAt.toLong()))
                w.blob(info.mods, MAX_PACKED)
                delta
            }
            is Patch -> {
                w.writeBytes("DMPT\u0001")
                delta
            }
        }
        w.blob(pack(d.encode(), 3), MAX_PACKED)
        w.write(d.digest())
    }

    private fun payload(
        key: Key, old: Key?, available: Set<Key>, dictionary: Lookup?, source: Lookup,
    ): Pair<Int, ByteArray> {
        if (key.obj.size == 0) return 0 to byteArrayOf()
        if (key in available) return 2 to byteArrayOf()
        val raw = checked(key, source(key))
        val full = full(key, raw)
        if (dictionary != null && key.kind != Kind.Raw && old?.kind == key.kind) {
            val delta = pack(raw, 3, checked(old, dictionary(old)), MAX_ENTRY + (1 shl 20))
            if (delta.size < full.second.size) return 3 to delta
        }
        return full
    }

    fun encode(out: OutputStream, base: Manifest?, source: Lookup) =
        encode(out, base, null, source)

    fun encode(out: OutputStream, base: Manifest?, uploadDictionary: Lookup?, source: Lookup) = runCatching {
        val records = records(base)
        val dictionary = when (this) {
            is Initial -> null
            is Patch -> source
            is Upload -> uploadDictionary
        }
        val digest = MessageDigest.getInstance("SHA-1")
        val limited = LimitedOutput(out, if (this is Patch) MAX_HISTORY.toLong() else MAX_UPLOAD)
        val w = DataOutputStream(DigestOutputStream(limited, digest))
        writeHeader(w)
        val available = base?.records?.entries()?.map { it.first }?.toHashSet().orEmpty()
        records.entries(base?.records).forEachIndexed { index, (key, old) ->
            val (codec, data) = payload(key, old, available, dictionary, source)
            w.number(index)
            w.writeByte(codec)
            w.blob(data, MAX_ENTRY)
        }
        digest.digest().also { if (this is Initial) limited.write(it) }
    }

    companion object {
        private fun readHeader(r: DataInputStream, type: StreamType): Envelope {
            val magic = r.readInt()
            require(r.readUnsignedByte() == 1)
            if (type == StreamType.Initial) {
                require(magic == 0x444d494e)
                return Initial(r.blob(MAX_PACKED), Manifest.decode(unpack(r.blob(MAX_PACKED))).getOrThrow())
            }
            val host = if (type == StreamType.Upload) r.uuid() else null
            val info = if (host != null) {
                require(magic == 0x444d5550)
                UploadInfo(r.uuid(), r.uuid(), java.lang.Long.reverseBytes(r.readLong()).toULong(), r.blob(MAX_PACKED))
            } else {
                require(magic == 0x444d5054)
                null
            }
            val delta = Delta.decode(unpack(r.blob(MAX_PACKED))).getOrThrow()
            require(r.bytes(20).contentEquals(delta.digest())) { "Changes digest" }
            if (info == null) return Patch(delta)
            require(host == delta.host)
            return Upload(info, delta)
        }

        /** Stage entries privately. An invalid trailer must prevent publication. */
        fun decode(
            input: InputStream, type: StreamType, base: Manifest?, uploadSha1: ByteArray?,
            lookup: Lookup, stage: Stage,
        ) = decodeFrames(input, type, base, uploadSha1, lookup) { key, raw, _ -> stage(key, raw) }

        /** Only independent full frames can be stored directly as ID8 objects. */
        fun decodeFrames(
            input: InputStream, type: StreamType, base: Manifest?, uploadSha1: ByteArray?,
            lookup: Lookup, stage: FrameStage,
        ) = decodeCheckedFrames(input, type, base, uploadSha1, lookup, {}, stage)

        fun decodeCheckedFrames(
            input: InputStream, type: StreamType, base: Manifest?, uploadSha1: ByteArray?,
            lookup: Lookup, beforePayload: (Envelope) -> Unit, stage: FrameStage,
        ) = runCatching {
            val limit = if (type == StreamType.Patch) MAX_HISTORY.toLong() else MAX_UPLOAD
            val digest = MessageDigest.getInstance("SHA-1")
            val stream = DigestInputStream(LimitedInput(input, limit), digest)
            val r = DataInputStream(stream)
            val header = readHeader(r, type)
            val records = header.records(base)
            beforePayload(header)
            val available = base?.records?.entries()?.map { it.first }?.toHashSet().orEmpty()
            records.entries(base?.records).forEachIndexed { index, (key, old) ->
                require(r.count(MAX_COUNT) == index)
                val codec = r.readUnsignedByte()
                val n = r.count(MAX_ENTRY)
                val size = key.obj.size
                require(size != 0 || (codec == 0 && n == 0))
                var independent: ByteArray? = null
                val raw = when (codec) {
                    0 -> {
                        require(n == size)
                        r.bytes(n)
                    }
                    1 -> {
                        val frame = r.bytes(n)
                        if (key.kind != Kind.Raw) independent = frame
                        unpackFull(frame, size)
                    }
                    2 -> {
                        require(n == 0 && key in available)
                        lookup(key)
                    }
                    3 -> {
                        require(type != StreamType.Initial && key.kind != Kind.Raw && old != null && old.kind == key.kind)
                        if (header is Upload) header.usesDictionary = true
                        val frame = r.bytes(n)
                        require(frame.size >= 5 && frame[4].toInt() and 4 != 0) { "Dictionary checksum required" }
                        unpack(frame, size, checked(old, lookup(old)))
                    }
                    else -> error("Invalid codec")
                }
                checked(key, raw)
                if (size > 0) stage(key, raw, independent)
            }
            stream.on(false)
            when (type) {
                StreamType.Initial -> require(digest.digest().contentEquals(r.bytes(20))) { "Initial digest" }
                StreamType.Upload -> require(digest.digest().contentEquals(requireNotNull(uploadSha1))) { "Upload digest" }
                StreamType.Patch -> Unit
            }
            r.end()
            header
        }
    }
}

internal fun writeWorld(output: OutputStream, manifest: Manifest, source: Lookup) = runCatching {
    manifest.host.checkV7()
    val out = DataOutputStream(output)
    out.writeBytes("DMWD\u0001")
    out.blob(pack(manifest.encode(), 3), MAX_PACKED)
    val shield = object : FilterOutputStream(out) {
        override fun close() = Unit
        override fun write(b: ByteArray, off: Int, len: Int) = out.write(b, off, len)
    }
    ZstdOutputStreamNoFinalizer(shield, 3).use { enc ->
        enc.setChecksum(true).setWindowLog(23)
        val w = DataOutputStream(enc)
        manifest.records.entries().forEachIndexed { i, (k, _) ->
            w.number(i)
            if (k.obj.size > 0) w.write(checked(k, source(k)))
        }
    }
}

// ZstdInputStream transparently concatenates frames. Expose exactly one checked
// frame to it without buffering a world or reading past the final checksum.
private class WorldFrame(private val input: DataInputStream) : InputStream() {
    private var chunk: ByteArray
    private var pos = 0
    private var last = false

    init {
        val prefix = input.bytes(5)
        val flags = prefix[4].toInt() and 255
        require(prefix.copyOf(4).contentEquals(zstdMagic) && flags and 4 != 0)
        val single = flags and 32 != 0
        val sizeBytes = when (flags ushr 6) {
            0 -> if (single) 1 else 0
            else -> 1 shl (flags ushr 6)
        }
        val dictBytes = intArrayOf(0, 1, 2, 4)[flags and 3]
        chunk = prefix + input.bytes(sizeBytes + dictBytes + if (single) 0 else 1)
    }

    override fun read(): Int {
        val b = ByteArray(1)
        return if (read(b, 0, 1) == -1) -1 else b[0].toInt() and 255
    }

    override fun read(b: ByteArray, off: Int, len: Int): Int {
        if (len == 0) return 0
        if (pos == chunk.size) {
            if (last) return -1
            val header = input.bytes(3)
            val bits = (header[0].toInt() and 255) or ((header[1].toInt() and 255) shl 8) or
                ((header[2].toInt() and 255) shl 16)
            last = bits and 1 != 0
            val type = (bits ushr 1) and 3
            val size = bits ushr 3
            require(type != 3 && size <= 131072)
            chunk = header + input.bytes((if (type == 1) 1 else size) + if (last) 4 else 0)
            pos = 0
        }
        val n = minOf(chunk.size - pos, len)
        chunk.copyInto(b, off, pos, pos + n)
        pos += n
        return n
    }
}

internal fun readWorld(input: InputStream, expected: Version, stage: Stage) =
    readWorldStaged(input, expected, {}, stage)

internal fun readWorldStaged(input: InputStream, expected: Version, onManifest: (Manifest) -> Unit, stage: Stage) = runCatching {
    val r = DataInputStream(input)
    require(r.readInt() == 0x444d5744 && r.readUnsignedByte() == 1)
    val manifest = Manifest.decode(unpack(r.blob(MAX_PACKED))).getOrThrow()
    manifest.host.checkV7()
    require(manifest.version() == expected)
    onManifest(manifest)
    ZstdInputStreamNoFinalizer(WorldFrame(r)).use { dec ->
        dec.setLongMax(23)
        val data = DataInputStream(dec)
        manifest.records.entries().forEachIndexed { i, (k, _) ->
            require(data.count(MAX_COUNT) == i)
            if (k.obj.size > 0) stage(k, checked(k, data.bytes(k.obj.size)))
        }
        data.end()
    }
    r.end()
    manifest
}
