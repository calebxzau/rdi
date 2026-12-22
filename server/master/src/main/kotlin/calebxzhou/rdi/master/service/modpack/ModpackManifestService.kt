package calebxzhou.rdi.master.service.modpack

import calebxzau.rdi.common.logging.Loggers
import calebxzau.rdi.common.model.ModpackFileManifest
import calebxzhou.rdi.common.archive.MODPACK_ARCHIVE_READ_LIMITS
import calebxzhou.rdi.common.archive.forEachArchiveEntryStreaming
import calebxzhou.rdi.common.archive.normalizeSafeArchivePath
import calebxzhou.rdi.common.archive.resolveClientPackEntryPath
import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.common.util.digestHex
import calebxzhou.rdi.common.util.sha1dig
import calebxzhou.rdi.master.service.clientManifestFile
import calebxzhou.rdi.master.service.clientPackFile
import calebxzhou.rdi.master.service.fullManifestFile
import calebxzhou.rdi.master.service.fullPackFile
import kotlinx.coroutines.Dispatchers
import calebxzau.rdi.common.model.ModpackInstallSnapshot
import calebxzau.rdi.common.model.RetiredModpackVersion
import calebxzhou.rdi.master.service.dir
import calebxzau.rdi.common.model.contentRevision
import calebxzau.rdi.common.model.installRevision
import calebxzhou.rdi.common.util.sha1
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import java.io.File
import java.io.RandomAccessFile
import java.nio.file.AtomicMoveNotSupportedException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.Locale

/**
 * File manifests (path, size, SHA-1) of a built version, stored next to its archives:
 * `<ver>-manifest-client.json` hashes the files of the client pack as players get them, and
 * `<ver>-manifest-full.json` hashes the uploaded pack with the [ModpackFileManifest.Side] of each file.
 */
object ModpackManifestService {
    private val lgr by Loggers
    private val json = Json {
        ignoreUnknownKeys = true
        encodeDefaults = false
    }
    internal data class ClientIndex(
        val manifest: ModpackFileManifest,
        val bySha1: Map<String, ModpackFileManifest.Entry>,
        val manifestTime: Long,
        val archiveTime: Long,
        val archiveLength: Long,
    )

    private val indices = object : LinkedHashMap<File, ClientIndex>(256, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<File, ClientIndex>) = size > 256
    }

    internal fun invalidate(version: Modpack.Version) {
        synchronized(indices) { indices.remove(version.clientManifestFile) }
    }

    private class HashedFile(val path: String, val size: Long, val sha1: String)

    private fun generateClient(version: Modpack.Version, store: ModpackClientBlobStore? = null): ModpackFileManifest {
        val archive = version.clientPackFile
        val files = when {
            !archive.isFile -> emptyList()
            store == null -> hashFiles(archive)
            else -> store.writing { hashFiles(archive, store = store) }
        }
        val client = manifest(version, files.map { ModpackFileManifest.Entry(it.path, it.size, it.sha1) })
            .copy(emptyClientPack = files.isEmpty(),
                clientArchiveSize = if (files.isEmpty()) 0L else archive.length(),
                clientArchiveSha1 = if (files.isEmpty()) null else archive.sha1)
        return client.copy(revision = client.contentRevision()).also {
            write(version.clientManifestFile, it)
            invalidate(version)
        }
    }

    /** Called after buildClientPack has confirmed either a real archive or an empty client. */
    internal fun generate(version: Modpack.Version, store: ModpackClientBlobStore? = ModpackClientBlobStore.shared): Result<Unit> = runCatching {
        val fullPack = version.fullPackFile
        if (!fullPack.isFile) throw RequestError("版本压缩文件不存在: ${fullPack.name}")
        val client = generateClient(version, store)
        val paths = mutableListOf<String>()
        val files = hashFiles(fullPack, paths)
        val sides = resolveSides(files.map { it.path }, client.files.map { it.path }, paths)
        val full = manifest(version, files.mapIndexed { i, file ->
            ModpackFileManifest.Entry(file.path, file.size, file.sha1, sides[i])
        })
        write(version.fullManifestFile, full.copy(revision = full.contentRevision()))
        lgr.info { "整合包${version.modpackId} V${version.name}文件清单已生成：客户端${client.files.size}个，完整${files.size}个" }
    }

    /** Only the outermost entry acquires the non-reentrant version lock. */
    internal suspend fun snapshot(requested: Modpack.Version): ModpackInstallSnapshot =
        ModpackVersionMutationLock.withLock(requested.modpackId, requested.name) {
            val pack = ModpackQueryService.getById(requested.modpackId) ?: throw RequestError("整合包不存在")
            val fresh = pack.versions.firstOrNull { it.name == requested.name } ?: throw RequestError("版本不存在")
            withContext(Dispatchers.IO) { snapshotLocked(pack, fresh) }
        }

    private fun snapshotLocked(pack: Modpack, fresh: Modpack.Version): ModpackInstallSnapshot {
        val manifest = clientIndexLocked(fresh).manifest
        return ModpackInstallSnapshot(manifest.modpackId, fresh.name, fresh.status, pack.mcVer, pack.modloader,
            installRevision(requireNotNull(manifest.revision), pack.modloader, fresh.mods, fresh.clientExtras),
            manifest, fresh.mods, fresh.clientExtras, fresh.publicationId)
    }

    private fun historyFile(pack: Modpack, name: String) =
        pack.dir.resolve(".history").resolve(sha1dig().digest(name.encodeToByteArray()).toHexString() + ".json")

    // Store before the conditional Mongo pull. A failed pull leaves the record hidden.
    internal fun preserveLocked(pack: Modpack, version: Modpack.Version) {
        val mods = version.mods.map { it.copy(downloadUrls = emptyList()) }
        val snapshot = if (version.status != Modpack.Status.OK) null else try {
            snapshotLocked(pack, version).copy(mods = mods,
                clientExtras = version.clientExtras.map { it.copy(downloadUrls = emptyList()) })
        } catch (error: Exception) {
            // A damaged upload must still be removable. Never invent an empty file list.
            lgr.warn(error) { "整合包${pack._id} 版本${version.name}清单不可用，仅保留Mod信息" }
            null
        }
        val record = RetiredModpackVersion(pack._id.toHexString(), version.name, snapshot,
            if (snapshot == null && version.status == Modpack.Status.OK) mods else emptyList())
        writeJson(historyFile(pack, version.name), json.encodeToString(record))
    }

    internal suspend fun retired(pack: Modpack, name: String): RetiredModpackVersion =
        ModpackVersionMutationLock.withLock(pack._id, name) {
            val current = ModpackQueryService.getById(pack._id) ?: throw RequestError("整合包不存在")
            if (current.versions.any { it.name == name }) throw RequestError("此版本未下架")
            val file = historyFile(current, name)
            val id = current._id.toHexString()
            if (Files.notExists(file.toPath())) return@withLock RetiredModpackVersion(id, name, null)
            val record = json.decodeFromString<RetiredModpackVersion>(file.readText())
            if (record.modpackId != id || record.version != name) throw RequestError("历史版本信息不匹配")
            record
        }

    /** Call under the version lock. The route guard can predate a rebuild or deletion. */
    internal suspend fun current(requested: Modpack.Version): Modpack.Version =
        ModpackQueryService.getById(requested.modpackId)?.versions?.firstOrNull { it.name == requested.name }
            ?: throw RequestError("版本不存在")

    /** A rebuild during quota reservation must never send new bytes under the previous ETag. */
    internal suspend fun openClientArchive(version: Modpack.Version, expected: ModpackFileManifest, refresh: Boolean = true): RandomAccessFile =
        ModpackVersionMutationLock.withLock(version.modpackId, version.name) {
            val fresh = if (refresh) current(version) else version
            val current = clientIndexLocked(fresh).manifest
            if (current.clientArchiveSha1 == null || current.revision != expected.revision)
                throw RequestError("客户端整合包已变更，请重试")
            RandomAccessFile(fresh.clientPackFile, "r")
        }

    internal suspend fun clientIndex(version: Modpack.Version, refresh: Boolean = true): ClientIndex =
        ModpackVersionMutationLock.withLock(version.modpackId, version.name) {
            withContext(Dispatchers.IO) { clientIndexLocked(if (refresh) current(version) else version) }
        }

    internal suspend fun clientManifest(version: Modpack.Version, refresh: Boolean = true) = clientIndex(version, refresh).manifest

    internal suspend fun fullManifest(version: Modpack.Version, refresh: Boolean = true): ModpackFileManifest =
        ModpackVersionMutationLock.withLock(version.modpackId, version.name) {
            withContext(Dispatchers.IO) {
                val version = if (refresh) current(version) else version
                if (!version.fullPackFile.isFile) throw RequestError("版本压缩文件不存在")
                clientIndexLocked(version)
                val file = version.fullManifestFile
                val full = readIfFresh(file, version)
                if (full != null && full.revision == full.contentRevision()) full else {
                    generate(version, store = null).getOrThrow()
                    json.decodeFromString<ModpackFileManifest>(file.readText())
                }
            }
        }

    internal fun deleteManifests(version: Modpack.Version) {
        version.clientManifestFile.delete()
        version.fullManifestFile.delete()
        invalidate(version)
    }

    private fun readIfFresh(file: File, version: Modpack.Version): ModpackFileManifest? {
        if (!file.isFile || file.lastModified() < version.clientPackFile.lastModified() ||
            file.lastModified() < version.fullPackFile.lastModified()) return null
        return json.decodeFromString<ModpackFileManifest>(file.readText()).also {
            if (it.modpackId != version.modpackId.toHexString() || it.version != version.name)
                throw RequestError("版本文件清单身份不一致")
        }
    }

    internal fun clientIndexLocked(version: Modpack.Version): ClientIndex {
        if (version.status != Modpack.Status.OK) throw RequestError("此版本未准备好或构建失败")
        val file = version.clientManifestFile
        val archive = version.clientPackFile
        synchronized(indices) { indices[file] }?.let {
            if (file.isFile && it.manifestTime == file.lastModified() && it.archiveTime == archive.lastModified()
                && it.archiveLength == archive.length() && it.manifestTime >= version.fullPackFile.lastModified()) return it
        }
        val existing = readIfFresh(file, version)
        val valid = existing != null && existing.revision != null && existing.revision == existing.contentRevision() &&
            if (existing.emptyClientPack) {
                existing.files.isEmpty() && existing.clientArchiveSize == 0L && existing.clientArchiveSha1 == null &&
                    (!archive.isFile || hashFiles(archive).isEmpty())
            } else {
                existing.files.isNotEmpty() && existing.clientArchiveSha1 != null &&
                    archive.isFile && existing.clientArchiveSize == archive.length()
            }
        val client = if (valid) requireNotNull(existing) else {
            if (!archive.isFile) {
                if (!version.fullPackFile.isFile) throw RequestError("客户端整合包缺失，请联系作者重建")
                ModpackArchiveService.buildClientPack(version)
            }
            if (version.fullPackFile.isFile) {
                generate(version, store = null).getOrThrow()
                json.decodeFromString<ModpackFileManifest>(file.readText())
            } else generateClient(version)
        }
        val current = version.clientPackFile
        return ClientIndex(client, client.files.associateBy { it.sha1 }, file.lastModified(),
            current.lastModified(), current.length()).also { synchronized(indices) { indices[file] = it } }
    }

    private fun manifest(version: Modpack.Version, files: List<ModpackFileManifest.Entry>) =
        ModpackFileManifest(version.modpackId.toHexString(), version.name, files)

    /** Hashes the files of [archive]; [entryPaths] also receives the directories. */
    private fun hashFiles(archive: File, entryPaths: MutableList<String>? = null, store: ModpackClientBlobStore? = null): List<HashedFile> {
        val files = mutableListOf<HashedFile>()
        val buffer = ByteArray(128 * 1024)
        forEachArchiveEntryStreaming(archive, MODPACK_ARCHIVE_READ_LIMITS) { entry, input ->
            entryPaths?.add(normalizeSafeArchivePath(entry.path))
            if (entry.isDirectory) return@forEachArchiveEntryStreaming
            if (store != null) {
                val hash = store.ingest(input, entry.size, buffer)
                files += HashedFile(normalizeSafeArchivePath(entry.path), entry.size, hash)
                return@forEachArchiveEntryStreaming
            }
            val digest = sha1dig()
            while (true) {
                val count = input.read(buffer)
                if (count < 0) break
                digest.update(buffer, 0, count)
            }
            files += HashedFile(normalizeSafeArchivePath(entry.path), entry.size, digest.digestHex())
        }
        return files
    }

    /**
     * Sides of the uploaded files: a file is on the client when it wins its client path and that path
     * survived into the client pack, and on the server when a host install copies it. [entryPaths]
     * picks the server root the way a host install does, directories included.
     */
    internal fun resolveSides(
        fullPaths: List<String>,
        clientPaths: List<String>,
        entryPaths: List<String> = fullPaths,
    ): List<ModpackFileManifest.Side> {
        val clientPathSet = clientPaths.map { it.lowercase(Locale.ROOT) }.toSet()
        val clientMapped = fullPaths.map { resolveClientPackEntryPath(it) }
        val clientWinners = mutableMapOf<String, Int>()
        clientMapped.forEachIndexed { index, mapped ->
            mapped ?: return@forEachIndexed
            val key = mapped.relativePath.lowercase(Locale.ROOT)
            val previous = clientWinners[key]
            if (previous == null || mapped.priority > clientMapped[previous]!!.priority) clientWinners[key] = index
        }
        val serverRoot = ModpackArchiveService.resolveServerInstallArchiveRootForBuild(entryPaths)
        return fullPaths.mapIndexed { index, path ->
            val clientKey = clientMapped[index]?.relativePath?.lowercase(Locale.ROOT)
            val onClient = clientKey != null && clientWinners[clientKey] == index && clientKey in clientPathSet
            val onServer = ModpackArchiveService.extractServerInstallRelativePathForBuild(path, serverRoot)
                ?.let(ModpackArchiveService::isInstalledOnHost) == true
            when {
                onClient && onServer -> ModpackFileManifest.Side.Both
                onClient -> ModpackFileManifest.Side.ClientOnly
                onServer -> ModpackFileManifest.Side.ServerOnly
                else -> ModpackFileManifest.Side.Neither
            }
        }
    }

    private fun write(file: File, manifest: ModpackFileManifest) = writeJson(file, json.encodeToString(manifest))

    internal fun writeJson(file: File, contents: String) {
        val target = file.toPath()
        Files.createDirectories(target.parent)
        val tmp = Files.createTempFile(target.parent, ".${file.name}-", ".tmp")
        try {
            Files.writeString(tmp, contents)
            try {
                Files.move(tmp, target, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
            } catch (_: AtomicMoveNotSupportedException) {
                Files.move(tmp, target, StandardCopyOption.REPLACE_EXISTING)
            }
        } finally {
            Files.deleteIfExists(tmp)
        }
    }
}
