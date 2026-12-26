package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Manifest
import calebxzau.rdi.mc.client.dm.v3.groupOf
import calebxzau.rdi.mc.client.dm.v3.region
import calebxzau.rdi.mc.dm.DmFrozenBatches
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.util.UUID
import java.util.zip.GZIPInputStream

/** Export an already completed capture on its worker. [stagedWorld] is the private WorldData copy. */
internal fun freezeDmCapture(
    incoming: Path,
    operation: UUID,
    base: Manifest?,
    stagedWorld: Path,
    world: DmWorldDataCapture.Capture,
    chunks: DmCapturedRegions,
    accept: (ByteArray) -> Int,
    active: () -> Unit = {},
): ByteArray {
    require(stagedWorld.isAbsolute && stagedWorld.normalize() == stagedWorld)
    require(!incoming.startsWith(stagedWorld) && !stagedWorld.startsWith(incoming))
    val previous = base?.let { manifest ->
        val slots = manifest.records.groups.flatMap { (group, slots) ->
            slots.keys.map { DmRegionChunkKey(group.region(), it) }
        }
        val version = manifest.version()
        DmFrozenBatches.Base(
            Json.parseToJsonElement(version.json().toString()).jsonObject,
            manifest.records.files.keys,
            slots.mapTo(linkedSetOf(), DmRegionChunkKey::frozenSlot),
        )
    }
    val batches = DmFrozenBatches(incoming, operation, previous, accept, active)
    val staged = world.files.mapTo(mutableSetOf()) { it.path }
    require("level.dat" in staged && world.files.sumOf { it.bytes } == world.capturedBytes)
    world.directories.forEach { batches.directory(it) }
    world.files.forEach { file ->
        active()
        DmWorldDataCapture.validatePath(file.path)
        val path = stagedWorld.resolve(file.path)
        var ancestor = path.parent
        while (ancestor.startsWith(stagedWorld)) {
            require(Files.isDirectory(ancestor, NOFOLLOW_LINKS))
            DmWorldDataCapture.rejectWindowsReparsePoint(ancestor)
            ancestor = ancestor.parent
        }
        require(Files.isRegularFile(path, NOFOLLOW_LINKS))
        DmWorldDataCapture.rejectWindowsReparsePoint(path)
        val nbt = file.path == "level.dat" || file.path == "level.dat_old" ||
            (file.path.endsWith(".dat") && isGzipNbt(path))
        Files.newInputStream(path, NOFOLLOW_LINKS).use { input ->
            batches.file(file.path, nbt, file.bytes, file.sha1, input)
        }
    }
    previous?.files?.minus(staged + world.directories.toSet())?.forEach(batches::removeFile)

    // Only the capture's explicit removals can delete a slot. Missing base slots fail at seal.
    val changed = mutableSetOf<DmRegionChunkKey>()
    for ((key, bytes) in chunks.changes) {
        require(changed.add(key))
        if (bytes == null) batches.delete(key.frozenSlot()) else batches.put(key.frozenSlot(), bytes)
    }
    for (key in chunks.hashes.keys - changed) batches.reuse(key.frozenSlot())
    return batches.seal()
}

private fun isGzipNbt(path: Path): Boolean = Files.newInputStream(path, NOFOLLOW_LINKS).buffered().use { input ->
    input.mark(2)
    if (input.read() != 0x1f || input.read() != 0x8b) return@use false
    input.reset()
    GZIPInputStream(input).use { it.read() == 10 }
}

private fun DmRegionChunkKey.frozenSlot(): DmFrozenBatches.Slot {
    val group = groupOf(region)
    require(group.region() == region) { "无效的区块路径 $region" }
    return DmFrozenBatches.Slot(group.dimension, group.x, group.z, group.folder, index)
}
