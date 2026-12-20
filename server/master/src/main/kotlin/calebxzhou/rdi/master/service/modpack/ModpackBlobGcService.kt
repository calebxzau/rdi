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

/** Observation only. Do not call clientIndexLocked here, it may rebuild historical packs. */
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
    )

    suspend fun report(): Result<Report?> = runCatching {
        val store = ModpackClientBlobStore.shared
        val before = store.generation
        val versions = ModpackService.dbcl.find().toList().flatMap { it.versions }
        scan(MODPACK_DATA_DIR.resolve(".blobs"), versions, System.currentTimeMillis()) {
            if (store.activeWriters != 0 || store.generation != before) 1 else 0
        }
    }

    internal fun scan(root: File, versions: List<Modpack.Version>, now: Long, writers: () -> Int): Report? {
        if (writers() != 0 || versions.any { it.status == Modpack.Status.WAIT || it.status == Modpack.Status.BUILDING }) return null
        val live = hashSetOf<String>()
        var archives = 0L
        for (version in versions.filter { it.status == Modpack.Status.OK }) {
            val file = version.clientManifestFile
            val archive = version.clientPackFile
            if (!file.isFile || file.lastModified() < maxOf(archive.lastModified(), version.fullPackFile.lastModified())) return null
            val manifest = json.decodeFromString<ModpackFileManifest>(file.readText())
            if (manifest.modpackId != version.modpackId.toHexString() || manifest.version != version.name ||
                manifest.revision != manifest.contentRevision() || (manifest.clientArchiveSize != archive.length() &&
                    !(manifest.emptyClientPack && manifest.files.isEmpty() && manifest.clientArchiveSize == 0L && manifest.clientArchiveSha1 == null))
            ) return null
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
                else if (Files.getLastModifiedTime(path).toMillis() > now - DAY) recent++
            }
        }
        if (writers() != 0) return null
        return Report(count, bytes, 100.0 * small / count.coerceAtLeast(1), active, recent, count - active - recent, archives)
    }
}
