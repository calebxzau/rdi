package calebxzau.rdi.mc.client.dm

import com.dynatrace.hash4j.hashing.Hashing

/** Skip only root long fields. Nested mod timestamps and all original bytes are preserved. */
internal class DmTerrainHash {
    private val lastUpdate = "LastUpdate".encodeToByteArray()
    private val inhabited = "InhabitedTime".encodeToByteArray()
    private val hash = Hashing.rapidhashV3().hashStream()
    private lateinit var bytes: ByteArray
    private var cursor = 0

    fun semantic(raw: ByteArray): Long {
        bytes = raw
        cursor = 0
        hash.reset()
        require(byte() == 10)
        skip(short())
        var start = 0
        while (true) {
            val field = cursor
            val type = byte()
            if (type == 0) break
            val length = short()
            val name = cursor
            skip(length)
            val omit = type == 4 && (matches(name, length, lastUpdate) || matches(name, length, inhabited))
            payload(type, 1)
            if (omit) {
                hash.putBytes(raw, start, field - start)
                start = cursor
            }
        }
        require(cursor == raw.size)
        return hash.putBytes(raw, start, cursor - start).asLong
    }

    private fun matches(offset: Int, size: Int, expected: ByteArray): Boolean =
        size == expected.size && java.util.Arrays.equals(bytes, offset, offset + size, expected, 0, size)

    private fun byte() = bytes[cursor++].toInt() and 255
    private fun short() = (byte() shl 8) or byte()
    private fun count() = ((short() shl 16) or short()).also { require(it in 0..(bytes.size - cursor)) }
    private fun skip(size: Int) {
        require(size in 0..(bytes.size - cursor))
        cursor += size
    }

    private fun payload(type: Int, depth: Int) {
        require(depth <= 512)
        when (type) {
            1 -> skip(1)
            2 -> skip(2)
            3, 5 -> skip(4)
            4, 6 -> skip(8)
            7 -> skip(count())
            8 -> skip(short())
            9 -> {
                val item = byte()
                repeat(count()) { payload(item, depth + 1) }
            }
            10 -> while (true) {
                val child = byte()
                if (child == 0) break
                skip(short())
                payload(child, depth + 1)
            }
            11 -> skip(Math.multiplyExact(count(), 4))
            12 -> skip(Math.multiplyExact(count(), 8))
            else -> error("未知NBT类型 $type")
        }
    }
}
