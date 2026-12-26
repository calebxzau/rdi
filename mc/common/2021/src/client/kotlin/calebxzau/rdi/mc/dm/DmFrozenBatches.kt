package calebxzau.rdi.mc.dm

import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import java.io.InputStream
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.nio.file.StandardOpenOption.WRITE
import java.nio.file.attribute.BasicFileAttributes
import java.security.MessageDigest
import java.util.HexFormat
import java.util.UUID

/** Single capture worker. The launcher owns the empty, private incoming directory and its lifetime. */
internal class DmFrozenBatches(
    private val incoming: Path,
    private val operation: UUID,
    private val base: Base?,
    private val accept: (ByteArray) -> Int,
    private val active: () -> Unit = {},
) {
    data class Base(
        val version: JsonObject,
        val files: Set<String>,
        val slots: Set<Slot>,
    )

    data class Slot(val dimension: String, val x: Int, val z: Int, val folder: Int, val slot: Int) {
        init {
            require(folder in 0..2 && slot in 0..1023)
            Math.multiplyExact(x, 32)
            Math.multiplyExact(z, 32)
            if (dimension !in setOf("", "DIM-1", "DIM1")) {
                validatePath(dimension)
                require(DIMENSION.matches(dimension))
            }
        }

        fun json() = buildJsonObject {
            put("dimension", dimension)
            put("x", x)
            put("z", z)
            put("folder", folder)
            put("slot", slot)
        }
    }

    private val files = linkedSetOf<String>()
    private val slots = linkedSetOf<Slot>()
    private data class WorldPath(val path: String, val directory: Boolean)

    private val paths = HashMap<String, WorldPath>()
    private val entries = mutableListOf<JsonObject>()
    private val payloads = mutableListOf<Path>()
    private val directoryKey: Any?
    private val buffer = ByteArray(1 shl 20)
    private var batchBytes = 0
    private var totalBytes = 0L
    private var sequence = 0
    private var pending: ByteArray? = null
    private var failed = false
    private var sealed = false

    init {
        require(operation.version() == 7 && operation.variant() == 2)
        require(incoming.isAbsolute && incoming.normalize() == incoming)
        directoryKey = checkDirectory()
        Files.newDirectoryStream(incoming).use { require(!it.iterator().hasNext()) { "DM暂存目录非空" } }
    }

    fun directory(path: String) = addFile(path, "dir")

    fun removeFile(path: String) = addFile(path, "removeFile")

    fun file(path: String, gzipNbt: Boolean, length: Long, sha1: String, input: InputStream) =
        addFile(path, if (gzipNbt) "nbt" else "raw", Payload(length, input, sha1))

    fun put(slot: Slot, bytes: ByteArray) = addSlot(slot, "put", Payload(bytes.size.toLong(), bytes.inputStream()))

    fun delete(slot: Slot) = addSlot(slot, "delete")

    fun reuse(slot: Slot) = addSlot(slot, "reuse")

    private data class Payload(val length: Long, val source: InputStream, val sha1: String? = null)

    private fun addFile(path: String, type: String, payload: Payload? = null) = add(type, payload) {
        validatePath(path)
        val lower = path.lowercase()
        require(!lower.endsWith(".mca") && !lower.endsWith(".mcc"))
        require(listOf("session.lock", "rdi/host.json").none { lower == it || lower.startsWith("${it}/") })
        val first = lower.substringBefore('/')
        if (first == "level.dat" || first == "level.dat_old") require(path == first && type != "dir")
        require(type != "removeFile" || base?.files?.contains(path) == true)
        require(files.add(path)) { "重复的DM文件路径 $path" }
        if (type != "removeFile") {
            var part = path
            while (part.isNotEmpty()) {
                val entry = WorldPath(part, type == "dir" || part != path)
                val previous = paths.putIfAbsent(part.lowercase(), entry)
                require(previous == null || previous == entry) { "DM路径冲突 $path" }
                part = part.substringBeforeLast('/', "")
            }
        }
        buildJsonObject { put("path", path) }
    }

    private fun addSlot(slot: Slot, type: String, payload: Payload? = null) = add(type, payload) {
        require(type == "put" || base?.slots?.contains(slot) == true)
        require(slots.add(slot)) { "重复的DM区块槽位 $slot" }
        slot.json()
    }

    private fun add(type: String, payload: Payload?, key: () -> JsonObject) {
        check(!sealed && !failed && pending == null)
        val length = payload?.length ?: 0L
        if (entries.size == MAX_BATCH_ENTRIES || batchBytes + length > MAX_BATCH_BYTES) flush()
        failed = true
        active()
        require(length in 0..MAX_BATCH_BYTES.toLong() && totalBytes + length <= MAX_CAPTURE_BYTES)
        require(type == "raw" || payload == null || length > 0)
        require(files.size + slots.size < MAX_ENTRIES)
        val fields = key()
        entries += buildJsonObject {
            put("type", type)
            fields.forEach { (name, value) -> put(name, value) }
            if (payload != null) {
                val name = "${files.size + slots.size - 1}.bin"
                put("file", name)
                put("length", length)
                put("sha1", copy(name, payload))
            }
        }
        batchBytes += length.toInt()
        totalBytes += length
        failed = false
    }

    private fun copy(name: String, payload: Payload): String {
        val path = incoming.resolve(name)
        val digest = MessageDigest.getInstance("SHA-1")
        var remaining = payload.length
        checkRoot()
        Files.newOutputStream(path, WRITE, CREATE_NEW, NOFOLLOW_LINKS).use { output ->
            payloads.add(path)
            while (remaining > 0) {
                active()
                val count = payload.source.read(buffer, 0, minOf(remaining, buffer.size.toLong()).toInt())
                require(count > 0) { "冻结文件提前结束 $name" }
                output.write(buffer, 0, count)
                digest.update(buffer, 0, count)
                remaining -= count
            }
            require(payload.source.read() == -1) { "冻结文件长度变化 $name" }
        }
        val sha1 = HexFormat.of().formatHex(digest.digest())
        require(payload.sha1 == null || sha1 == payload.sha1) { "冻结文件摘要不符 $name" }
        return sha1
    }

    /** An unacknowledged descriptor can be retried byte-for-byte. No new writes may overtake it. */
    fun flush() {
        check(!sealed && !failed)
        if (entries.isEmpty()) return
        val marker = incoming.resolve("${sequence}.ready")
        if (pending == null) {
            failed = true
            active()
            checkRoot()
            check(payloads.all { Files.isRegularFile(it, NOFOLLOW_LINKS) }) { "DM暂存文件缺失或已变更" }
            val json = buildJsonObject {
                put("operationId", operation.toString())
                put("sequence", sequence)
                putJsonArray("entries") { entries.forEach { add(it) } }
            }.toString().encodeToByteArray()
            require(json.size <= MAX_DESCRIPTOR)
            val temp = incoming.resolve("${sequence}.tmp")
            Files.write(temp, json, WRITE, CREATE_NEW, NOFOLLOW_LINKS)
            active()
            checkRoot()
            check(Files.notExists(marker, NOFOLLOW_LINKS))
            Files.move(temp, marker, ATOMIC_MOVE)
            pending = json
            failed = false
        }
        active()
        checkRoot()
        check(accept(checkNotNull(pending).copyOf()) == sequence) { "DM批次确认序号不匹配" }
        failed = true
        checkRoot()
        Files.delete(marker)
        payloads.forEach { Files.delete(it) }
        payloads.clear()
        entries.clear()
        pending = null
        batchBytes = 0
        sequence++
        failed = false
    }

    fun seal(): ByteArray {
        check(!sealed && !failed && pending == null)
        flush()
        sealed = true
        active()
        check(sequence > 0) { "DM冻结批次为空" }
        checkRoot()
        if (base != null) {
            check(files.containsAll(base.files) && slots.containsAll(base.slots)) { "DM基准清单存在未声明项" }
        }
        return buildJsonObject {
            put("operationId", operation.toString())
            put("batchCount", sequence)
            put("expectedBase", base?.version ?: JsonNull)
            putJsonArray("files") { files.forEach { add(JsonPrimitive(it)) } }
            putJsonArray("slots") { slots.forEach { add(it.json()) } }
        }.toString().encodeToByteArray().also { require(it.size <= MAX_SEAL) }
    }

    private fun checkRoot() {
        check(checkDirectory() == directoryKey) { "DM暂存目录已变更" }
    }

    private fun checkDirectory(): Any? {
        var path: Path? = incoming
        var key: Any? = null
        while (path != null) {
            val attrs = Files.readAttributes(path, BasicFileAttributes::class.java, NOFOLLOW_LINKS)
            require(attrs.isDirectory && !attrs.isSymbolicLink)
            if (path.fileSystem.separator == "\\") {
                val flags = Files.getAttribute(path, "dos:attributes", NOFOLLOW_LINKS) as Int
                require(flags and 0x400 == 0) { "DM暂存目录包含重解析点" }
            }
            if (path == incoming) key = attrs.fileKey()
            path = path.parent
        }
        return key
    }

    companion object {
        const val MAX_BATCH_ENTRIES = 256
        const val MAX_BATCH_BYTES = 64 shl 20
        private const val MAX_DESCRIPTOR = 1 shl 20
        private const val MAX_SEAL = 16 shl 20
        private const val MAX_ENTRIES = 100_000
        private const val MAX_CAPTURE_BYTES = 8192L shl 20
        private val DIMENSION = Regex("""dimensions/[a-z0-9_.-]+/[a-z0-9_./-]+""")
        private val DEVICE = Regex("""CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[1-9¹²³]""")

        private fun validatePath(path: String) {
            require(path.encodeToByteArray(throwOnInvalidSequence = true).size in 1..1024 && path.count { it == '/' } < 64)
            for (part in path.split('/')) {
                require(part.isNotEmpty() && part.last() !in ". " && part.none { it.isISOControl() || it in "\\:*?\"<>|" })
                require(!DEVICE.matches(part.substringBefore('.').trimEnd().uppercase()))
            }
        }
    }
}
