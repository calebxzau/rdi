package calebxzau.rdi.media

import java.nio.ByteBuffer

object AvifCodec {
    private const val FTYP_OFFSET = 4
    private const val FTYP_HEADER_SIZE = 16
    private const val BRAND_SIZE = 4

    fun isAvif(input: ByteArray): Boolean = isAvif(ByteBuffer.wrap(input))

    fun isAvif(input: ByteBuffer): Boolean {
        val view = input.slice()
        if (view.remaining() < FTYP_HEADER_SIZE || !view.matchesAscii(FTYP_OFFSET, "ftyp")) return false

        val boxSize = view.readUInt32(0)
        if (boxSize < FTYP_HEADER_SIZE || boxSize > view.remaining() || boxSize == 1L) return false

        val boxEnd = boxSize.toInt()
        return view.isAvifBrand(8) ||
            (FTYP_HEADER_SIZE until boxEnd step BRAND_SIZE).any { view.isAvifBrand(it) }
    }

    fun decode(input: ByteArray): Result<Avif.Image> = runCatching {
        Avif.decode(input, 16384, Avif.Source.RDI_TEXTURE)
    }

    private fun ByteBuffer.isAvifBrand(offset: Int): Boolean =
        matchesAscii(offset, "avif") || matchesAscii(offset, "avis")

    private fun ByteBuffer.matchesAscii(offset: Int, value: String): Boolean =
        offset >= 0 && offset + value.length <= remaining() &&
            value.indices.all { index -> get(offset + index).toInt() == value[index].code }

    private fun ByteBuffer.readUInt32(offset: Int): Long =
        ((get(offset).toLong() and 0xFF) shl 24) or
            ((get(offset + 1).toLong() and 0xFF) shl 16) or
            ((get(offset + 2).toLong() and 0xFF) shl 8) or
            (get(offset + 3).toLong() and 0xFF)
}
