package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.HostCacheCoordinator
import calebxzau.rdi.mc.client.dm.v3.deleteTree
import calebxzau.rdi.mc.client.dm.v3.durable
import calebxzau.rdi.mc.client.dm.v3.moveAtomic
import calebxzau.rdi.mc.client.dm.v3.syncDirectory
import net.minecraft.util.DirectoryLock
import org.slf4j.LoggerFactory
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.nio.file.StandardOpenOption.*
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

internal object DmDiskCleanup {
    private val logger = LoggerFactory.getLogger(DmDiskCleanup::class.java)
    private const val CREATE_LOCK = "create.lock"
    private const val UPLOADING = "upload.started"
    private const val WORKSPACE = "rdi-dm-create-v1"
    // On POSIX, closing a second descriptor for a locked file may release this process's lock.
    private val creating = ConcurrentHashMap.newKeySet<Path>()

    /** A workspace without our marker may belong to a game running an older client. */
    class Workspace(val path: Path, private val channel: FileChannel) : AutoCloseable {
        fun beforeUpload() = durable(path.resolve(UPLOADING), byteArrayOf(1))

        fun installed() {
            Files.delete(path.resolve(UPLOADING))
            syncDirectory(path)
        }

        override fun close() {
            channel.close()
            creating.remove(path)
            deferred(path) { cleanWorkspace(path) }
        }
    }

    fun create(dm: Path): Workspace = HostCacheCoordinator.write(dm.resolve("locks/create")) {
        val path = Files.createTempDirectory(dm, "create-")
        val channel = FileChannel.open(path.resolve(CREATE_LOCK), CREATE_NEW, WRITE)
        try {
            checkNotNull(channel.tryLock())
            channel.write(ByteBuffer.wrap(WORKSPACE.encodeToByteArray()))
            channel.force(true)
            creating.add(path)
            Workspace(path, channel)
        } catch (error: Throwable) {
            channel.close()
            throw error
        }
    }

    private fun cleanWorkspace(path: Path) {
        HostCacheCoordinator.write(path.parent.resolve("locks/create")) {
            val marker = path.resolve(CREATE_LOCK)
            if (path in creating || !Files.isDirectory(path, NOFOLLOW_LINKS)) return@write
            if (!Files.isRegularFile(marker, NOFOLLOW_LINKS) || !Files.notExists(path.resolve(UPLOADING), NOFOLLOW_LINKS))
                return@write
            if (!Files.notExists(path.resolve("pending-upload"), NOFOLLOW_LINKS)) return@write
            if (Files.size(marker) != WORKSPACE.length.toLong() || Files.readString(marker) != WORKSPACE) return@write
            FileChannel.open(marker, WRITE, NOFOLLOW_LINKS).use { channel ->
                channel.tryLock()?.close() ?: return@write
            }
            checkTree(path)
            // The common guard keeps another scanner out while deleting the closed Windows lock file.
            deleteManaged(path, marker)
        }
    }

    /** The hosting and rescue paths are shared across account/origin-specific object pools. */
    fun <T> withHost(cache: DmWorldCache, block: () -> T): T =
        HostCacheCoordinator.write(cache.dm.resolve("locks/${cache.hostId}")) { block() }

    fun sweep(dm: Path, config: DmConfig, account: UUID) {
        if (!Files.isDirectory(dm, NOFOLLOW_LINKS)) return
        deferred(dm) {
            children(dm).filter { it.fileName.toString().startsWith("create-") }.forEach { path ->
                deferred(path) { cleanWorkspace(path) }
            }
            val game = dm.parent.parent
            val hosts = listOf("hosting", "rescue").flatMap { children(dm.resolve(it)) }.mapNotNull { path ->
                val name = path.fileName.toString()
                if (name.length != 36) return@mapNotNull null
                val host = try { UUID.fromString(name) } catch (_: IllegalArgumentException) { return@mapNotNull null }
                host.takeIf { it.toString() == name }
            }.distinct()
            for (host in hosts) {
                val cache = DmWorldCache(game, host, config, account)
                deferred(cache.directory) {
                    if (!Files.isRegularFile(cache.root.resolve("lock"), NOFOLLOW_LINKS)) return@deferred
                    HostCacheCoordinator.write(cache.root) {
                        withHost(cache) {
                            cleanHosting(cache)
                            pruneRescue(cache)
                        }
                    }
                }
            }
        }
    }

    fun cleanHosting(cache: DmWorldCache) {
        val dir = cache.directory
        if (!Files.isDirectory(dir, NOFOLLOW_LINKS) || !Files.isRegularFile(dir.resolve("session-meta.json"), NOFOLLOW_LINKS))
            return
        val meta = cache.session.read()
        if (meta.state == DmWorldSession.State.Clean && meta.upload == null && idle(dir)) {
            deleteManaged(dir, dir.resolve("session-meta.json"))
        }
    }

    private fun rescueDirectory(cache: DmWorldCache): Path {
        val root = cache.dm.resolve("rescue")
        Files.createDirectories(root)
        check(!Files.isSymbolicLink(root))
        DmWorldDataCapture.rejectWindowsReparsePoint(root)
        return root
    }

    /** Keep the original receipt information even if the periodic body is missing.
     * The live metadata still references the old upload until the archive is durable. */
    fun archivePeriodic(cache: DmWorldCache, active: () -> Unit) {
        val root = rescueDirectory(cache)
        val archive = Files.createDirectory(root.resolve("${cache.hostId}-${newCycle()}"))
        val metadata = cache.directory.resolve("session-meta.json")
        durable(archive.resolve(metadata.fileName), Files.readAllBytes(metadata), active)
        syncDirectory(root)
        val pending = cache.directory.resolve("pending-upload")
        if (!Files.notExists(pending, NOFOLLOW_LINKS)) {
            active()
            moveAtomic(pending, archive.resolve(pending.fileName))
            syncDirectory(archive)
            syncDirectory(cache.directory)
        }
    }

    fun rescue(cache: DmWorldCache, active: () -> Unit) {
        val dir = cache.directory
        val dest = rescueDirectory(cache).resolve(cache.hostId.toString())
        checkTree(dir)
        if (!Files.notExists(dest, NOFOLLOW_LINKS)) {
            checkTree(dest)
            check(!locked(dest)) { "本机抢救副本正在使用中" }
            active()
            moveAtomic(dest, dest.resolveSibling("${cache.hostId}-${newCycle()}"))
            syncDirectory(dest.parent)
        }
        // A crash before publication leaves the source and the rotated copy intact.
        active()
        moveAtomic(dir, dest)
        syncDirectory(dest.parent)
        syncDirectory(dir.parent)
        deferred(dest) { pruneRescue(cache) }
    }

    private fun pruneRescue(cache: DmWorldCache) {
        val dest = cache.dm.resolve("rescue/${cache.hostId}")
        if (!Files.isDirectory(dest, NOFOLLOW_LINKS)) return
        checkTree(dest)
        cache.session.readFrom(dest)
        if (!Files.isRegularFile(dest.resolve("${DmWorldCache.WORLD_NAME}/level.dat"), NOFOLLOW_LINKS) || locked(dest)) return
        for (old in children(dest.parent)) {
            val name = old.fileName.toString()
            val prefix = "${cache.hostId}-"
            if (!name.startsWith(prefix) || name.length != prefix.length + 36) continue
            deferred(old) {
                if (UUID.fromString(name.removePrefix(prefix)).toString() != name.removePrefix(prefix)) return@deferred
                if (idle(old) && cache.session.readFrom(old).upload == null) {
                    deleteManaged(old, old.resolve("session-meta.json"))
                }
            }
        }
    }

    private fun idle(dir: Path): Boolean {
        if (!Files.notExists(dir.resolve("pending-upload"), NOFOLLOW_LINKS)) return false
        checkTree(dir)
        return !locked(dir)
    }

    private fun locked(dir: Path): Boolean {
        val world = dir.resolve(DmWorldCache.WORLD_NAME)
        return Files.isDirectory(world, NOFOLLOW_LINKS) && DirectoryLock.isLocked(world)
    }

    fun checkTree(dir: Path) {
        check(!Files.isSymbolicLink(dir.parent))
        DmWorldDataCapture.rejectWindowsReparsePoint(dir.parent)
        Files.walk(dir).use { paths ->
            paths.forEach { path ->
                check(!Files.isSymbolicLink(path))
                DmWorldDataCapture.rejectWindowsReparsePoint(path)
            }
        }
    }

    private fun children(dir: Path): List<Path> {
        if (!Files.isDirectory(dir, NOFOLLOW_LINKS)) return emptyList()
        DmWorldDataCapture.rejectWindowsReparsePoint(dir)
        return Files.list(dir).use { it.toList() }
    }

    /** Keep the ownership marker until the other files are gone, so cleanup can resume after a crash. */
    private fun deleteManaged(dir: Path, marker: Path) {
        children(dir).filter { it != marker }.forEach(::deleteTree)
        Files.delete(marker)
        Files.delete(dir)
    }

    private inline fun deferred(path: Path, block: () -> Unit) {
        try {
            block()
        } catch (error: Exception) {
            logger.warn("DM disk cleanup deferred for {}", path, error)
        }
    }
}
