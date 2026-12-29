@file:OptIn(kotlin.uuid.ExperimentalUuidApi::class)

package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import java.nio.file.Files
import java.nio.file.Path
import java.util.UUID
import java.util.zip.GZIPInputStream

internal fun newCycle() = UUID.fromString(kotlin.uuid.Uuid.generateV7().toString())

/** Work files are private to the capture. They never enter the read-only pool before a receipt. */
internal class DmWorldBuilder(private val dir: Path, private val base: Manifest?, private val active: () -> Unit) {
    private val sources = HashMap<Key, Path>()
    private val chunks = DmCapturedRegions()
    val hashes get() = chunks.hashes
    val time = System.currentTimeMillis()
    lateinit var target: Manifest
        private set
    private lateinit var changes: Records

    private fun record(kind: Kind, bytes: ByteArray, file: Path? = null): ObjectRef {
        val key = Key(kind, ObjectRef(bytes))
        val prior = sources[key]
        if (prior != null) key.obj.verify(bytes, Files.readAllBytes(prior))
        else sources[key] = file ?: Files.write(dir.resolve("raw-${sources.size}"), bytes)
        return key.obj
    }

    private fun file(path: Path): FileOp {
        require(Files.size(path) <= MAX_ENTRY)
        val bytes = Files.readAllBytes(path)
        if (path.fileName.toString().endsWith(".dat") && bytes.size > 2 &&
            bytes[0] == 0x1f.toByte() && bytes[1] == 0x8b.toByte()) {
            val raw = GZIPInputStream(bytes.inputStream()).use { it.readNBytes(MAX_ENTRY + 1) }
            if (raw.size in 1..MAX_ENTRY && raw[0] == 10.toByte()) return FileOp.Nbt(record(Kind.Nbt, raw))
        }
        return FileOp.Raw(record(Kind.Raw, bytes, path))
    }

    fun capture(root: Path, keep: Set<SyncChunkKey>, tick: DmTickCapture?, confirmed: Map<DmRegionChunkKey, Long>, finalHealth: DmSaveHealthTracker? = null) {
        val old = base?.records ?: Records()
        val occupiedSlots = old.groups.mapKeys { (group, _) -> group.region() }.mapValues { (_, slots) -> slots.keys }
        chunks.collect(root, keep, tick, confirmed, occupiedSlots, System.nanoTime() + DmWorldSyncTiming.CHUNK_STAGE_NANOS, finalHealth, active)
        tick?.checkFiles()
        val world = dir.resolve("world")
        val capture = DmWorldDataCapture.capture(root, world, DmWorldSyncPolicy.EMPTY,
            deadlineNanos = System.nanoTime() + DmWorldSyncTiming.WORLD_CAPTURE_NANOS,
            frozen = tick?.filesForStaging().orEmpty()) { active(); false }.getOrThrow()
        tick?.checkFiles()
        val groups = old.groups.mapValuesTo(HashMap()) { it.value.toMutableMap() }
        val update = HashMap<Group, MutableMap<Int, Chunk>>()
        for ((key, bytes) in chunks.changes) {
            active()
            val g = groupOf(key.region)
            val slots = groups.getOrPut(g) { HashMap() }
            val change = if (bytes == null) {
                if (slots.remove(key.index) == null) continue
                Chunk.Delete
            } else {
                val obj = record(Kind.entries[g.folder], bytes)
                if ((slots[key.index] as? Chunk.Put)?.obj == obj) continue
                Chunk.Put(obj, (time / 1000).toUInt()).also { slots[key.index] = it }
            }
            update.getOrPut(g) { HashMap() }[key.index] = change
        }
        chunks.changes.clear()
        val files = HashMap<String, FileOp>()
        capture.directories.forEach { files[it] = FileOp.Dir }
        capture.files.forEach { active(); files[it.path] = file(world.resolve(it.path)) }
        val changed = files.filter { old.files[it.key] != it.value }.toMutableMap()
        for (path in old.files.keys - files.keys) changed[path] = FileOp.Delete
        changes = Records(update, changed)
        require(base?.sequence != UInt.MAX_VALUE) { "房间存档版本号已用尽" }
        target = Manifest(base?.host ?: zeroId, (base?.sequence ?: 0u) + 1u, newCycle(),
            Records(groups.filterValues { it.isNotEmpty() }, files))
    }

    fun initial(meta: ByteArray, path: Path) = write(path, Envelope.Initial(meta, target))

    fun upload(info: UploadInfo, path: Path, pool: WorldPool, uploadDictionary: Boolean = false): String {
        val before = requireNotNull(base)
        // REUSE_BASE is valid only after comparing new raw bytes to the actual base object.
        val known = before.records.entries().map { it.first }.toHashSet()
        for ((key, source) in sources) {
            active()
            if (key in known) key.obj.verify(Files.readAllBytes(source), pool.store.get(key))
        }
        val delta = Delta(before.host, before.version(), target.version(), changes)
        val dictionary: Lookup? = if (uploadDictionary) pool.store::get else null
        return write(path, Envelope.Upload(info, delta), dictionary)
    }

    private fun write(path: Path, stream: Envelope, dictionary: Lookup? = null): String {
        val sha = Files.newOutputStream(path).buffered().use { out ->
            stream.encode(out, base, dictionary) { k -> active(); Files.readAllBytes(sources.getValue(k)) }.getOrThrow()
        }
        return java.util.HexFormat.of().formatHex(sha)
    }
}
