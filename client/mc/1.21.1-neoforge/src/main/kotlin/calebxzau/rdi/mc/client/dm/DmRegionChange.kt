package calebxzau.rdi.mc.client.dm

data class DmRegionChunkKey(val region: String, val index: Int)

data class DmRegionChange(
    val key: DmRegionChunkKey,
    val timestamp: Int,
    val bytes: ByteArray?,
    val sectors: Int,
) {
    val sizeBytes: Long get() = (bytes?.size ?: 0).toLong()
}
