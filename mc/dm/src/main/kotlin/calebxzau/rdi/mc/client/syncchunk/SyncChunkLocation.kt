package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.syncchunk.SyncChunkKey

internal fun syncChunkLocation(key: SyncChunkKey): String {
    val dimension = when (key.dimensionId) {
        "minecraft:overworld" -> "主世界"
        "minecraft:the_nether" -> "下界"
        "minecraft:the_end" -> "末地"
        else -> key.dimensionId
    }
    return "$dimension X=${key.chunkX * 16 + 8} Z=${key.chunkZ * 16 + 8}"
}
