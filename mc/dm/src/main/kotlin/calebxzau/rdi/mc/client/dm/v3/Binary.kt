package calebxzau.rdi.mc.client.dm.v3

import com.dynatrace.hash4j.hashing.Hashing
import com.github.luben.zstd.Zstd
import com.github.luben.zstd.ZstdCompressCtx
import com.github.luben.zstd.ZstdInputStreamNoFinalizer
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.FilterOutputStream
import java.io.OutputStream
import java.security.DigestOutputStream
import java.security.MessageDigest
import java.util.UUID

internal const val MAX_ENTRY = 64 shl 20
internal const val MAX_MANIFEST = 16 shl 20
internal const val MAX_PACKED = 8 shl 20
internal const val MAX_COUNT = 100_000
internal const val MAX_UPLOAD = 512L shl 20
internal const val MAX_WORLD = 8192L shl 20
internal const val MAX_HISTORY = 32 shl 20

internal fun rawHash(bytes: ByteArray): Long = Hashing.rapidhashV3().hashBytesToLong(bytes)
internal fun UUID.checkV7() = require(version() == 7 && variant() == 2) { "Expected UUIDv7" }

internal fun DataInputStream.var64(): ULong = uleb(10, 1)

private fun DataInputStream.uleb(limit: Int, maxEnd: Int): ULong {
    var v = 0uL
    for (i in 0..<limit) {
        val b = readUnsignedByte()
        require(i + 1 != limit || b <= maxEnd) { "ULEB128 overflow" }
        v = v or ((b and 127).toULong() shl (7 * i))
        if (b < 128) {
            require(i == 0 || b != 0) { "Nonminimal ULEB128" }
            return v
        }
    }
    error("Invalid ULEB128")
}

internal fun DataOutputStream.var64(value: ULong) {
    var v = value
    while (v >= 128uL) {
        writeByte(v.toInt() or 128)
        v = v shr 7
    }
    writeByte(v.toInt())
}

internal fun DataInputStream.uint(): UInt = uleb(5, 15).toUInt()
internal fun DataInputStream.count(max: Int): Int = uint().also { require(it <= max.toUInt()) }.toInt()
internal fun DataInputStream.zig(): Int = uint().toInt().let { (it ushr 1) xor -(it and 1) }
internal fun DataInputStream.bytes(n: Int): ByteArray = readNBytes(n).also { require(it.size == n) { "Truncated field" } }
internal fun DataInputStream.blob(max: Int) = bytes(count(max))
internal fun DataInputStream.uuid() = UUID(readLong(), readLong())
internal fun DataInputStream.le() = Integer.reverseBytes(readInt()).toUInt()
internal fun DataInputStream.version() = Version(uint(), uuid(), bytes(20))
internal fun DataInputStream.end() = require(read() < 0) { "Trailing data" }

internal fun DataOutputStream.uint(value: UInt) = var64(value.toULong())
internal fun DataOutputStream.zig(value: Int) = uint(((value shl 1) xor (value shr 31)).toUInt())
internal fun DataOutputStream.le(value: UInt) = writeInt(Integer.reverseBytes(value.toInt()))
internal fun DataOutputStream.number(value: Int, canonical: Boolean = false) {
    require(value >= 0)
    if (canonical) le(value.toUInt()) else uint(value.toUInt())
}
internal fun DataOutputStream.blob(bytes: ByteArray, max: Int) {
    require(bytes.size <= max)
    number(bytes.size)
    write(bytes)
}
internal fun DataOutputStream.uuid(id: UUID) {
    writeLong(id.mostSignificantBits)
    writeLong(id.leastSignificantBits)
}
internal fun DataOutputStream.version(v: Version, canonical: Boolean = false) {
    if (canonical) le(v.sequence) else uint(v.sequence)
    uuid(v.cycle)
    write(v.digest)
}

internal class LimitedOutput(out: OutputStream, private var left: Long) : FilterOutputStream(out) {
    override fun write(b: Int) {
        require(left > 0) { "DM size limit" }
        left--
        out.write(b)
    }
    override fun write(b: ByteArray, off: Int, len: Int) {
        require(len <= left) { "DM size limit" }
        left -= len
        out.write(b, off, len)
    }
}

internal fun encoded(max: Int, block: DataOutputStream.() -> Unit): ByteArray {
    val buf = ByteArrayOutputStream()
    DataOutputStream(LimitedOutput(buf, max.toLong())).block()
    return buf.toByteArray()
}

internal fun sha1(block: DataOutputStream.() -> Unit): ByteArray {
    val digest = MessageDigest.getInstance("SHA-1")
    DataOutputStream(DigestOutputStream(OutputStream.nullOutputStream(), digest)).block()
    return digest.digest()
}

internal fun pack(raw: ByteArray, level: Int, dict: ByteArray? = null, max: Int = MAX_PACKED): ByteArray =
    ZstdCompressCtx().use { ctx ->
        ctx.setLevel(level).setChecksum(true).setWindowLog(23)
        if (dict != null) ctx.loadDict(dict)
        ctx.compress(raw).also { require(it.size <= max) }
    }

internal val zstdMagic = byteArrayOf(0x28, 0xb5.toByte(), 0x2f, 0xfd.toByte())

internal fun unpack(frame: ByteArray, max: Int = MAX_MANIFEST, dict: ByteArray? = null): ByteArray {
    require(frame.size >= 5 && frame.copyOfRange(0, 4).contentEquals(zstdMagic))
    require(Zstd.findFrameCompressedSize(frame) == frame.size.toLong()) { "Trailing Zstd data" }
    return ZstdInputStreamNoFinalizer(frame.inputStream()).use { input ->
        input.setLongMax(23)
        if (dict != null) input.setDict(dict)
        input.readNBytes(max + 1).also { require(it.size <= max) { "Zstd expansion limit" } }
    }
}
