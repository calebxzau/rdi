package calebxzhou.rdi.master.service.modpack

import calebxzhou.rdi.common.archive.MODPACK_ARCHIVE_READ_LIMITS
import calebxzhou.rdi.common.archive.forEachArchiveEntryStreaming
import calebxzhou.rdi.common.archive.normalizeSafeArchivePath
import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.common.util.digestHex
import calebxzhou.rdi.common.util.sha1
import calebxzhou.rdi.common.util.sha1dig
import calebxzhou.rdi.master.MODPACK_DATA_DIR
import calebxzhou.rdi.master.service.clientPackFile
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import java.io.InputStream
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.NoSuchFileException
import java.nio.file.StandardCopyOption
import java.nio.file.attribute.BasicFileAttributes
import java.nio.file.attribute.FileTime
import java.util.concurrent.atomic.AtomicInteger

internal class ModpackClientBlobStore(
    internal val root: File,
    private val digest: (File) -> String = { it.sha1 },
) {
    companion object {
        val shared by lazy { ModpackClientBlobStore(MODPACK_DATA_DIR.resolve(".blobs")) }
        val hashPattern = Regex("[0-9a-f]{40}")
    }

    val tmp = root.resolve(".tmp")
    private val writers = AtomicInteger()
    private val writes = java.util.concurrent.atomic.AtomicLong()
    val generation get() = writes.get()
    val activeWriters get() = writers.get()

    fun cleanStartupTemps() {
        if (!tmp.isDirectory) return
        Files.list(tmp.toPath()).use { files ->
            files.filter { it.fileName.toString().startsWith("blob-") || it.fileName.toString().startsWith("delta-") }
                .forEach { Files.deleteIfExists(it) }
        }
    }

    fun <T> writing(block: () -> T): T {
        synchronized(writers) { writers.incrementAndGet() }
        try {
            return block()
        } finally {
            writes.incrementAndGet()
            writers.decrementAndGet()
        }
    }

    // A build cannot start publishing blobs between the last epoch check and unlink.
    fun deleteOrphan(hash: String, epoch: Long, cutoff: Long): Long? = synchronized(writers) {
        if (generation != epoch || activeWriters != 0) return null
        val target = file(hash)
        if (!Files.isDirectory(root.toPath(), LinkOption.NOFOLLOW_LINKS) ||
            !Files.isDirectory(target.parentFile.toPath(), LinkOption.NOFOLLOW_LINKS)) return null
        val current = stamp(target) ?: return null
        if (current.modified.toMillis() > cutoff) return null
        Files.delete(target.toPath())
        current.size
    }

    fun file(hash: String): File {
        require(hashPattern.matches(hash))
        return root.resolve(hash.take(2)).resolve(hash)
    }

    private data class Stamp(val key: Any?, val size: Long, val modified: FileTime, val created: FileTime)
    private data class Verified(val stamp: Stamp, val checkedAt: Long)

    // Bound memory and coalesce concurrent Range checks even across different versions.
    private val stripes = Array(64) { LinkedHashMap<String, Verified>() }

    private fun stamp(target: File): Stamp? = try {
        val attrs = Files.readAttributes(target.toPath(), BasicFileAttributes::class.java, LinkOption.NOFOLLOW_LINKS)
        if (attrs.isRegularFile) Stamp(attrs.fileKey(), attrs.size(), attrs.lastModifiedTime(), attrs.creationTime()) else null
    } catch (_: NoSuchFileException) {
        null
    }

    private fun hit(hash: String, size: Long): Boolean {
        val target = file(hash)
        if (size < 4L * 1024 * 1024) {
            if (!target.isFile || target.length() != size || digest(target) != hash) return false
            Files.setLastModifiedTime(target.toPath(), FileTime.fromMillis(System.currentTimeMillis()))
            return true
        }
        val stripe = stripes[hash.hashCode().and(Int.MAX_VALUE) % stripes.size]
        synchronized(stripe) {
            val current = stamp(target) ?: return false
            if (current.size != size) return false
            val cached = stripe[hash]
            if (cached != null && cached.stamp == current && System.nanoTime() - cached.checkedAt < 60_000_000_000L) {
                return true
            }
            stripe.remove(hash)
            // Refresh GC age once per verification window. Hash between two stable observations.
            Files.setLastModifiedTime(target.toPath(), FileTime.fromMillis(System.currentTimeMillis()))
            val before = stamp(target) ?: return false
            if (before.size != size || digest(target) != hash || stamp(target) != before) return false
            // Windows providers can return a null fileKey. Creation time, size and
            // modification time still identify the generation within this short window.
            if (stripe.size >= 32) stripe.remove(stripe.keys.first())
            stripe[hash] = Verified(before, System.nanoTime())
            return true
        }
    }

    /** Hash while copying from the archive. Publish only complete, verified objects. */
    fun ingest(input: InputStream, size: Long, buffer: ByteArray, expected: String? = null): String {
        val temp = Files.createTempFile(Files.createDirectories(tmp.toPath()), "blob-", ".part")
        try {
            val digest = sha1dig()
            Files.newOutputStream(temp).use { output ->
                while (true) {
                    val n = input.read(buffer)
                    if (n < 0) break
                    digest.update(buffer, 0, n)
                    output.write(buffer, 0, n)
                }
            }
            val hash = digest.digestHex()
            check(Files.size(temp) == size && (expected == null || expected == hash)) { "客户端归档与清单不一致" }
            if (!hit(hash, size)) {
                val target = file(hash).toPath()
                Files.createDirectories(target.parent)
                try {
                    Files.move(temp, target, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
                } catch (_: java.nio.file.AtomicMoveNotSupportedException) {
                    Files.move(temp, target, StandardCopyOption.REPLACE_EXISTING)
                }
            }
            return hash
        } finally {
            Files.deleteIfExists(temp)
        }
    }

    /** Authorize every hash before examining the global store. One scan fills a whole batch. */
    suspend fun resolveOrMaterialize(
        version: Modpack.Version,
        hashes: List<String>,
        limit: Long = Long.MAX_VALUE,
        refresh: Boolean = true,
    ): Map<String, File>? = withContext(Dispatchers.IO) {
        ModpackVersionMutationLock.withLock(version.modpackId, version.name) {
            val current = if (refresh) ModpackManifestService.current(version) else version
            val index = ModpackManifestService.clientIndexLocked(current)
            val requested = hashes.distinct().sorted().map { index.bySha1[it] ?: return@withLock null }
            if (requested.sumOf { it.size } > limit) throw RequestError("请求的文件超过大小限制")
            val damaged = requested.filterNot { hit(it.sha1, it.size) }.toSet()
            if (damaged.isNotEmpty()) writing {
                // A tar.zst must be streamed from the beginning. Fill this version once, not once per Range or batch.
                val missing = index.bySha1.values.filter { it in damaged || !file(it.sha1).isFile }.associateBy { it.path }.toMutableMap()
                val buffer = ByteArray(128 * 1024)
                forEachArchiveEntryStreaming(current.clientPackFile, MODPACK_ARCHIVE_READ_LIMITS) { entry, input ->
                    if (!entry.isDirectory) {
                        val wanted = missing.remove(normalizeSafeArchivePath(entry.path))
                        if (wanted != null) ingest(input, wanted.size, buffer, wanted.sha1)
                    }
                }
                check(missing.isEmpty()) { "客户端归档缺少清单文件" }
            }
            requested.associate { it.sha1 to file(it.sha1) }
        }
    }
}
