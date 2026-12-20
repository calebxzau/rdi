package calebxzhou.rdi.master.service.modpack

import calebxzau.rdi.common.model.ModpackFileManifest
import calebxzau.rdi.common.model.contentRevision
import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.master.MODPACK_DATA_DIR
import calebxzhou.rdi.master.service.ModpackService
import calebxzhou.rdi.master.service.clientManifestFile
import calebxzhou.rdi.master.service.clientPackFile
import calebxzhou.rdi.master.service.fullPackFile
import kotlinx.coroutines.flow.toList
import kotlinx.serialization.json.Json
import java.io.File
import java.nio.file.Files
import java.nio.file.LinkOption

/** Only collect() mutates storage. Keep scan() usable for read-only diagnostics. */
internal object ModpackBlobGcService {
    private const val DAY = 86_400_000L
    private val json = Json { ignoreUnknownKeys = true }

    data class Report(
        val count: Long,
        val bytes: Long,
        val smallPercent: Double,
        val active: Long,
        val orphanRecent: Long,
        val orphanOlder: Long,
        val archiveBytes: Long,
        val dryRun: Boolean = true,
        val deleted: Long = 0,
        val freedBytes: Long = 0,
    )

    suspend fun report(): Result<Report?> = runCatching {
        val store = ModpackClientBlobStore.shared
        val before = store.generation
        val versions = ModpackService.dbcl.find().toList().flatMap { it.versions }
        scan(MODPACK_DATA_DIR.resolve(".blobs"), versions, System.currentTimeMillis()) {
            if (store.activeWriters != 0 || store.generation != before) 1 else 0
        }
    }

    suspend fun collect(): Result<Report?> = runCatching {
        val store = ModpackClientBlobStore.shared
        if (!store.root.exists()) return@runCatching null
        val epoch = store.generation
        val versions = ModpackService.dbcl.find().toList().flatMap { it.versions }
        if (versions.any { it.status == Modpack.Status.WAIT || it.status == Modpack.Status.BUILDING }) return@runCatching null
        // Legacy archives may never have been requested by a recent launcher.
        for (version in versions.filter { it.status == Modpack.Status.OK }) {
            val file = version.clientManifestFile
            if (!file.isFile || file.lastModified() < maxOf(version.clientPackFile.lastModified(), version.fullPackFile.lastModified()) ||
                json.decodeFromString<ModpackFileManifest>(file.readText()).revision == null) {
                ModpackManifestService.clientManifest(version)
            }
        }
        sweep(store, versions, System.currentTimeMillis(), epoch)
    }

    internal fun sweep(store: ModpackClientBlobStore, versions: List<Modpack.Version>, now: Long, epoch: Long): Report? {
        val root = store.root
        if (!Files.isDirectory(root.toPath(), LinkOption.NOFOLLOW_LINKS)) return null
        val state = root.resolve(".unreferenced.json")
        val previous = if (Files.notExists(state.toPath())) emptyMap() else
            json.decodeFromString<Map<String, Long>>(state.readText())
        val pending = mutableMapOf<String, Long>()
        val report = scan(root, versions, now, { hash, modified ->
            // Age starts on first observed absence, never from an old upload date.
            val since = previous[hash]?.takeIf { it in modified..now } ?: now
            pending[hash] = since
        }) { if (store.generation != epoch || store.activeWriters != 0) 1 else 0 } ?: return null
        val cutoff = now - 7 * DAY
        var deleted = 0L
        var freed = 0L
        val iterator = pending.iterator()
        while (iterator.hasNext()) {
            val (hash, since) = iterator.next()
            if (since > cutoff) continue
            val bytes = store.deleteOrphan(hash, epoch, cutoff) ?: continue
            iterator.remove()
            deleted++
            freed += bytes
        }
        ModpackManifestService.writeJson(state, json.encodeToString(pending))
        return report.copy(dryRun = false, deleted = deleted, freedBytes = freed)
    }

    internal fun scan(
        root: File, versions: List<Modpack.Version>, now: Long,
        orphan: (String, Long) -> Unit = { _, _ -> }, writers: () -> Int,
    ): Report? {
        if (writers() != 0 || versions.any { it.status == Modpack.Status.WAIT || it.status == Modpack.Status.BUILDING }) return null
        val live = hashSetOf<String>()
        var archives = 0L
        for (version in versions.filter { it.status == Modpack.Status.OK }) {
            val file = version.clientManifestFile
            val archive = version.clientPackFile
            if (!file.isFile || file.lastModified() < maxOf(archive.lastModified(), version.fullPackFile.lastModified())) return null
            val manifest = json.decodeFromString<ModpackFileManifest>(file.readText())
            if (manifest.modpackId != version.modpackId.toHexString() || manifest.version != version.name ||
                manifest.revision != manifest.contentRevision()) return null
            if (manifest.emptyClientPack) {
                if (manifest.files.isNotEmpty() || manifest.clientArchiveSize != 0L || manifest.clientArchiveSha1 != null) return null
            } else if (!archive.isFile || manifest.files.isEmpty() || manifest.clientArchiveSha1 == null ||
                manifest.clientArchiveSize != archive.length()) return null
            if (manifest.files.any { !ModpackClientBlobStore.hashPattern.matches(it.sha1) }) return null
            manifest.files.mapTo(live) { it.sha1 }
            archives += archive.length()
        }
        var count = 0L
        var bytes = 0L
        var small = 0L
        var active = 0L
        var recent = 0L
        if (root.exists()) Files.walk(root.toPath(), 2).use { paths ->
            paths.filter { Files.isRegularFile(it, LinkOption.NOFOLLOW_LINKS) }.forEach { path ->
                val hash = path.fileName.toString()
                if (!ModpackClientBlobStore.hashPattern.matches(hash) || path.parent.fileName.toString() != hash.take(2)) return@forEach
                val size = Files.size(path)
                bytes += size
                count++
                if (size < 256 * 1024) small++
                if (hash in live) active++
                else {
                    val modified = Files.getLastModifiedTime(path, LinkOption.NOFOLLOW_LINKS).toMillis()
                    if (modified > now - DAY) recent++
                    orphan(hash, modified)
                }
            }
        }
        if (writers() != 0) return null
        return Report(count, bytes, 100.0 * small / count.coerceAtLeast(1), active, recent, count - active - recent, archives)
    }
}
