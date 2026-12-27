package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import com.google.gson.JsonParser
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.slf4j.LoggerFactory
import java.io.DataInputStream
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.nio.file.StandardOpenOption.WRITE
import java.util.UUID
import java.util.concurrent.TimeUnit
import java.util.zip.CRC32

/** A read-only view of the launcher's confirmed manifest. WorldPool construction would mutate the cache. */
internal fun readLauncherBase(cache: DmWorldCache, expected: Version): Manifest {
    fun read(path: Path, limit: Int): ByteArray {
        var current = path
        while (current.startsWith(cache.dm)) {
            require(!Files.isSymbolicLink(current))
            DmWorldDataCapture.rejectWindowsReparsePoint(current)
            current = current.parent
        }
        require(Files.isRegularFile(path, NOFOLLOW_LINKS))
        return Files.newInputStream(path, NOFOLLOW_LINKS).use { it.readNBytes(limit + 1) }
            .also { require(it.size in 1..limit) }
    }
    val pointer = read(cache.root.resolve("current.bin"), 61)
    require(pointer.size >= 57)
    DataInputStream(pointer.inputStream()).use { input ->
        require(input.uuid() == cache.hostId && input.version() == expected) { "启动器存档基准已变化" }
        require(input.le().toLong() == CRC32().apply { update(pointer, 0, pointer.size - 4) }.value)
        input.end()
    }
    val name = "${expected.sequence}_${expected.cycle}.bin"
    val bytes = read(cache.root.resolve("manifests").resolve(name), MAX_PACKED)
    val manifest = Manifest.decode(unpack(bytes)).getOrThrow()
    require(manifest.host == cache.hostId && manifest.version() == expected) { "启动器存档清单不符" }
    return manifest
}

internal data class DmReceipt(val host: UUID, val confirmed: Version) {
    companion object {
        fun parse(result: JsonObject): DmReceipt {
            val reply = JsonParser.parseString(result.toString()).asJsonObject
            val host = UUID.fromString(reply["hostId"].asString)
            require(host != zeroId)
            return DmReceipt(host, reply.getAsJsonObject("confirmed").asVersion())
        }
    }
}

/** One operation on the capture worker. Only the launcher owns the incoming directory and published data. */
internal class DmLauncherCapture(
    private val session: DmBridge.Session,
    private val game: Path,
    private val cache: DmWorldCache?,
    private val expected: Version?,
    private val gateway: UUID?,
    private val finalDeadline: Long?,
    private val active: () -> Unit,
    private val operation: (DmBridge.Session, String, UUID?, JsonObject, Long) -> JsonObject = DmIpc::operation,
) : AutoCloseable {
    private val logger = LoggerFactory.getLogger(DmLauncherCapture::class.java)
    private val captureId = newCycle().toString()
    private val host = cache?.hostId
    private var base: Manifest? = null
    private var incoming: Path? = null
    private var pending = false

    init {
        require(game.isAbsolute && game.normalize() == game)
        require((cache == null) == (gateway == null) && (expected == null) == (gateway == null))
        require(finalDeadline == null || gateway != null)
    }

    private fun remainingMillis(): Long {
        val deadline = finalDeadline ?: return TimeUnit.MINUTES.toMillis(10)
        val remaining = TimeUnit.NANOSECONDS.toMillis(deadline - System.nanoTime())
        check(remaining in 1..20_000L) { "退出同步超时" }
        return remaining
    }

    private fun submit(method: String, fields: JsonObject): JsonObject {
        active()
        return operation(session, method, host, fields, remainingMillis())
    }

    /** A previous receipt can change the base. The caller must recapture before sending any bytes. */
    fun begin(): Version? {
        check(!pending && incoming == null)
        val version = expected?.json()?.let { Json.parseToJsonElement(it.toString()) }
        val fields = buildJsonObject {
            put("captureId", captureId)
            put("base", version ?: JsonNull)
            put("sessionId", gateway?.toString())
        }
        active()
        val timeout = remainingMillis()
        // A lost reply or a racing cancellation can leave this capture open.
        // The launcher checks captureId before releasing the staging directory.
        pending = true
        val response = operation(session, "dm.capture.begin", host, fields, timeout)
        if ("confirmed" in response) {
            require(expected != null && "incoming" !in response)
            pending = false
            val confirmed = JsonParser.parseString(response.getValue("confirmed").toString()).asJsonObject.asVersion()
            require(confirmed.sequence > expected.sequence) { "启动器返回了过期存档基准" }
            return confirmed
        }
        val directory = Path.of(response.getValue("incoming").jsonPrimitive.content)
        require(directory.parent == game && directory.fileName.toString().startsWith("dm-incoming-")) {
            "启动器暂存目录不在游戏实例内"
        }
        incoming = directory
        if (cache != null) base = readLauncherBase(cache, checkNotNull(expected))
        return null
    }

    fun capture(
        root: Path,
        keep: Set<SyncChunkKey>,
        tick: DmTickCapture?,
        confirmed: Map<DmRegionChunkKey, Long>,
        health: DmSaveHealthTracker?,
        meta: ByteArray,
        capturedAtMs: Long,
        beforeSeal: () -> Unit = {},
    ): Pair<DmReceipt, Map<DmRegionChunkKey, Long>> {
        check(pending)
        val chunks = DmCapturedRegions()
        val occupied = base?.records?.groups.orEmpty().mapKeys { it.key.region() }.mapValues { it.value.keys }
        chunks.collect(root, keep, tick, confirmed, occupied, System.nanoTime() + DmWorldSyncTiming.CHUNK_STAGE_NANOS,
            health, active)
        tick?.checkFiles()
        val workspace = Files.createTempDirectory(game, "dm-world-capture-")
        try {
            val staged = workspace.resolve("world")
            val world = DmWorldDataCapture.capture(
                root, staged, DmWorldSyncPolicy.EMPTY,
                deadlineNanos = System.nanoTime() + DmWorldSyncTiming.WORLD_CAPTURE_NANOS,
                frozen = tick?.filesForStaging().orEmpty(),
            ) { active(); false }.getOrThrow()
            tick?.checkFiles()
            return transfer(staged, world, chunks, meta, capturedAtMs, beforeSeal) to chunks.hashes
        } finally {
            runCatching { deleteTree(workspace) }.onFailure { logger.warn("DM冻结副本清理失败", it) }
        }
    }

    internal fun transfer(
        stagedWorld: Path,
        world: DmWorldDataCapture.Capture,
        chunks: DmCapturedRegions,
        meta: ByteArray,
        capturedAtMs: Long,
        beforeSeal: () -> Unit = {},
    ): DmReceipt {
        check(pending)
        val directory = checkNotNull(incoming)
        var sequence = 0
        val seal = freezeDmCapture(directory, UUID.fromString(captureId), base, stagedWorld, world, chunks, {
            val reply = submit("dm.capture.batch", buildJsonObject {
                put("captureId", captureId)
                put("sequence", sequence)
            })
            val accepted = reply.getValue("sequence").jsonPrimitive.int
            check(accepted == sequence) { "启动器确认的批次序号不符" }
            sequence++
            accepted
        }, active)
        active()
        Files.write(directory.resolve("meta.json"), meta, WRITE, CREATE_NEW, NOFOLLOW_LINKS)
        Files.write(directory.resolve("seal.json"), seal, WRITE, CREATE_NEW, NOFOLLOW_LINKS)
        beforeSeal()
        val fields = buildJsonObject {
            put("captureId", captureId)
            put("capturedAtMs", capturedAtMs)
            if (finalDeadline != null) put("remainingMs", remainingMillis())
        }
        active()
        val timeout = remainingMillis()
        pending = false
        val receipt = DmReceipt.parse(operation(session, "dm.capture.seal", host, fields, timeout))
        require(host == null || receipt.host == host)
        require(receipt.confirmed.sequence == (expected?.sequence ?: 0u) + 1u) { "启动器确认版本不符" }
        return receipt
    }

    override fun close() {
        if (!pending || session.ended.isDone) return
        pending = false
        val interrupted = Thread.interrupted()
        try {
            operation(session, "dm.capture.abort", host, buildJsonObject {
                put("captureId", captureId)
            }, 10_000L)
        } catch (error: Exception) {
            logger.warn("DM冻结任务终止失败 {}", captureId, error)
            throw error
        } finally {
            if (interrupted) Thread.currentThread().interrupt()
        }
    }
}
