package calebxzau.rdi.mc.client.dm.v3

import java.io.DataInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.channels.OverlappingFileLockException
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.nio.file.StandardCopyOption.*
import java.nio.file.StandardOpenOption.*
import java.util.UUID
import java.util.concurrent.CancellationException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.locks.ReentrantLock
import java.util.zip.CRC32
import org.slf4j.LoggerFactory

internal fun removeTree(path: Path) = runCatching { deleteTree(path) }

internal fun deleteTree(path: Path) {
    if (Files.exists(path, NOFOLLOW_LINKS)) Files.walk(path).use { paths ->
        paths.sorted(Comparator.reverseOrder()).forEach { Files.deleteIfExists(it) }
    }
}

internal fun moveAtomic(from: Path, to: Path) {
    for (attempt in 1..6) {
        try {
            Files.move(from, to, ATOMIC_MOVE, REPLACE_EXISTING)
            return
        } catch (e: java.nio.file.FileSystemException) {
            if (attempt == 6) throw e
            Thread.sleep(attempt * 50L)
        }
    }
}

internal fun syncDirectory(dir: Path) {
    if (java.io.File.separatorChar != '\\') FileChannel.open(dir, READ).use { it.force(true) }
}

internal fun durable(path: Path, bytes: ByteArray, check: () -> Unit = {}) {
    Files.createDirectories(path.parent)
    val tmp = Files.createTempFile(path.parent, "publish-", ".tmp")
    try {
        FileOutputStream(tmp.toFile()).use { it.write(bytes); it.fd.sync() }
        check()
        moveAtomic(tmp, path)
        syncDirectory(path.parent)
    } finally {
        Files.deleteIfExists(tmp)
    }
}

internal class ObjectCollision : IOException("存档校验冲突，已停止同步")

internal interface ObjectStore {
    fun exists(key: Key): Boolean
    fun get(key: Key): ByteArray
    fun put(key: Key, raw: ByteArray, frame: ByteArray? = null)
    fun verify(key: Key): Boolean
    fun gc(live: Set<Key>)
}

internal class FileObjects(val dir: Path, private val active: () -> Unit = {}) : ObjectStore {
    private val pending = HashSet<Path>()
    private val tmp = dir.resolve(".tmp")
    init {
        Files.createDirectories(tmp)
        for (i in 0..15) Files.createDirectories(dir.resolve(i.toString(16)))
    }

    fun path(k: Key): Path {
        val hash = k.obj.hash.toULong().toString(16).padStart(16, '0')
        return dir.resolve("${hash.first()}/${k.kind.ordinal}_${hash}_${k.obj.size}.obj")
    }

    override fun exists(key: Key) = key.obj.size == 0 || Files.isRegularFile(path(key), NOFOLLOW_LINKS)
    fun payload(key: Key): ByteArray {
        if (key.obj.size == 0) return byteArrayOf()
        val path = path(key)
        require(Files.isRegularFile(path, NOFOLLOW_LINKS) && Files.size(path) in 1..(MAX_ENTRY + (1 shl 20)).toLong())
        return Files.readAllBytes(path)
    }

    override fun get(key: Key): ByteArray {
        val bytes = payload(key)
        return checked(key, if (key.kind == Kind.Raw) bytes else unpackFull(bytes, key.obj.size))
    }

    override fun verify(key: Key): Boolean {
        active()
        if (!exists(key)) return false
        try {
            get(key)
            return true
        } catch (e: Exception) {
            active()
            if (e is java.nio.file.FileSystemException || e is CancellationException) throw e
            Files.deleteIfExists(path(key))
            return false
        }
    }

    override fun put(key: Key, raw: ByteArray, frame: ByteArray?) {
        active()
        key.obj.verify(raw)
        if (key.obj.size == 0) return
        if (verify(key)) {
            if (!raw.contentEquals(get(key))) throw ObjectCollision()
            return
        }
        val payload = when {
            key.kind == Kind.Raw -> raw
            frame != null -> frame
            else -> pack(raw, 7, max = MAX_ENTRY + (1 shl 20))
        }
        val target = path(key)
        val part = Files.createTempFile(tmp, "object-", ".tmp")
        try {
            Files.write(part, payload)
            active()
            moveAtomic(part, target)
            pending.add(target)
        } finally {
            Files.deleteIfExists(part)
        }
    }

    fun ensureDurable(keys: Set<Key>) {
        for (key in keys) if (key.obj.size != 0) pending.add(path(key))
    }

    fun flush() {
        for (path in pending) {
            active()
            FileChannel.open(path, WRITE).use { it.force(true) }
        }
        pending.map { it.parent }.toSet().forEach(::syncDirectory)
        pending.clear()
    }

    override fun gc(live: Set<Key>) {
        val paths = live.mapTo(HashSet(), ::path)
        for (i in 0..15) Files.list(dir.resolve(i.toString(16))).use { files ->
            files.forEach {
                active()
                if (it !in paths && it.fileName.toString().endsWith(".obj")) Files.deleteIfExists(it)
            }
        }
    }
}

internal object HostCacheCoordinator {
    private class Slot {
        val lock = ReentrantLock(true)
        var gen = 0L
        var writer: Thread? = null
        var reserved: Long? = null
    }
    private val slots = ConcurrentHashMap<Path, Slot>()

    fun cancel(root: Path) {
        slots[root]?.let { slot ->
            synchronized(slot) {
                slot.gen++
                slot.writer?.interrupt()
            }
        }
    }

    fun <T> write(root: Path, replace: Boolean = false, cancelled: () -> Boolean = { false }, block: (() -> Unit) -> T): T {
        val slot = slots.computeIfAbsent(root) { Slot() }
        val gen = synchronized(slot) {
            if (Thread.currentThread().isInterrupted || cancelled()) throw CancellationException("存档同步已取消")
            if (replace) slot.writer?.interrupt()
            if (!replace && slot.reserved != null) throw IOException("存档同步进行中")
            slot.gen++
            slot.reserved = slot.gen
            slot.gen
        }
        fun active() {
            if (Thread.currentThread().isInterrupted || synchronized(slot) { slot.gen != gen } || cancelled())
                throw CancellationException("存档同步已取消")
        }
        var locked = false
        try {
            slot.lock.lockInterruptibly()
            locked = true
            synchronized(slot) { active(); slot.writer = Thread.currentThread() }
            Files.createDirectories(root)
            FileChannel.open(root.resolve("lock"), CREATE, WRITE).use { file ->
                val lock = try { file.tryLock() } catch (_: OverlappingFileLockException) { null }
                checkNotNull(lock) { "另一游戏进程正在同步这个房间" }.use {
                    active()
                    Files.setLastModifiedTime(root.resolve("lock"), java.nio.file.attribute.FileTime.fromMillis(System.currentTimeMillis()))
                    return block(::active)
                }
            }
        } finally {
            synchronized(slot) {
                if (locked) slot.writer = null
                if (slot.reserved == gen) slot.reserved = null
            }
            if (locked) slot.lock.unlock()
        }
    }
}

/** All mutations occur under HostCacheCoordinator and the OS file lock. */
internal class WorldPool(val root: Path, val host: UUID, val active: () -> Unit) {
    private val logger = LoggerFactory.getLogger(WorldPool::class.java)
    private val pointer = root.resolve("current.bin")
    private val staging = root.resolve("staging/target.manifest.bin")
    private val manifests = root.resolve("manifests")
    val store: FileObjects
    init {
        active()
        deleteTree(root.resolve("objects/.tmp"))
        store = FileObjects(root.resolve("objects"), active)
    }

    private fun manifestFile(v: Version) = manifests.resolve("${v.sequence}_${v.cycle}.bin")
    private fun read(path: Path): Manifest {
        require(Files.size(path) in 1..MAX_PACKED.toLong())
        return Manifest.decode(unpack(Files.readAllBytes(path))).getOrThrow().also { require(it.host == host) }
    }

    fun current(full: Boolean = false): Manifest? {
        if (!Files.exists(pointer)) return null
        try {
            require(Files.size(pointer) in 57..61)
            val bytes = Files.readAllBytes(pointer)
            val r = DataInputStream(bytes.inputStream())
            require(r.uuid() == host)
            val id = r.version()
            require(r.le().toLong() == CRC32().apply { update(bytes, 0, bytes.size - 4) }.value)
            r.end()
            val m = read(manifestFile(id))
            require(m.version() == id)
            for ((k, _) in m.records.entries()) if (k.obj.size > 0) {
                active()
                require(if (full) store.verify(k) else store.exists(k) && Files.size(store.path(k)) > 0)
            }
            return m
        } catch (e: Exception) {
            active()
            if (e is CancellationException || e is java.nio.file.AccessDeniedException) throw e
            logger.warn("DM cache needs repair for {}", host, e)
            invalidate()
            return null
        }
    }

    fun invalidate() {
        active()
        durable(root.resolve("repair"), byteArrayOf(1), active)
        Files.deleteIfExists(pointer)
    }

    fun repairing() = Files.exists(root.resolve("repair")) || Files.exists(staging)
    fun discardTarget() { active(); Files.deleteIfExists(staging) }

    fun resume(): Manifest? {
        if (!Files.exists(staging)) return null
        return try { read(staging) } catch (e: Exception) {
            logger.warn("Invalid staged manifest", e)
            discardTarget()
            null
        }
    }

    fun stage(m: Manifest) {
        require(m.host == host)
        durable(staging, pack(m.encode(), 3), active)
    }

    fun missing(m: Manifest): List<Int> {
        val seen = HashSet<Key>()
        val indices = ArrayList<Int>()
        m.records.entries().forEachIndexed { index, (k, _) ->
            if (k.obj.size > 0 && seen.add(k) && !store.verify(k)) indices.add(index)
        }
        return indices
    }

    fun publish(m: Manifest) {
        require(m.host == host)
        val id = m.version()
        val live = m.records.entries().map { it.first }.toSet()
        require(live.all { store.verify(it) }) { "存档内容不完整" }
        // Objects surviving an interrupted transfer were renamed but may never
        // have reached flush(). Include them in the durability barrier on resume.
        if (Files.exists(staging)) {
            val previous = current()?.records?.entries()?.map { it.first }?.toHashSet().orEmpty()
            store.ensureDurable(live - previous)
        }
        store.flush()
        val file = manifestFile(id)
        durable(file, pack(m.encode(), 3), active)
        val head = encoded(64) { uuid(host); version(id) }
        val crc = CRC32().apply { update(head) }.value
        durable(pointer, encoded(64) { write(head); le(crc.toUInt()) }, active)
        finishPublication(m, live)
    }

    /** Also used if we restarted between advancing current.bin and removing the staging target. */
    fun finishPublication(m: Manifest, live: Set<Key> = m.records.entries().map { it.first }.toSet()) {
        val file = manifestFile(m.version())
        try {
            discardTarget()
            Files.deleteIfExists(root.resolve("repair"))
            store.gc(live)
            Files.list(manifests).use { files -> files.filter { it != file }.forEach { active(); Files.deleteIfExists(it) } }
        } catch (e: IOException) {
            logger.warn("DM cache cleanup deferred for {}", host, e)
        }
    }
}
