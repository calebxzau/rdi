package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import net.minecraft.util.DirectoryLock
import org.slf4j.LoggerFactory
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.nio.file.StandardOpenOption.*
import java.security.MessageDigest
import java.util.HexFormat
import java.util.UUID

internal class DmWorldSession(private val cache: DmWorldCache) {
    private val dir = cache.directory
    private val world = cache.world
    private val metadata = dir.resolve("session-meta.json")
    private val pending = dir.resolve("pending-upload")
    private val body = pending.resolve("upload.dmup")
    private val logger = LoggerFactory.getLogger(DmWorldSession::class.java)
    enum class State { Hosting, FinalUploadTimedOut, FinalSaveFailed, Clean }
    enum class Choice { CompleteUpload, DamagedWorld, PreserveLocal }
    enum class Decision { RestoreUpload, RescueLocal, UseHost, Cancel }
    class RecoveryCancelled : java.util.concurrent.CancellationException("已取消接管")
    data class Pending(val target: Version, val sha: String, val final: Boolean)
    data class Meta(val opened: Version, val confirmed: Version, val state: State, val upload: Pending? = null)

    fun read(): Meta = readFrom(dir)

    internal fun readFrom(directory: Path): Meta {
        val json = JsonParser.parseString(Files.readString(directory.resolve(metadata.fileName))).asJsonObject
        // Only the official HTTPS backup node used by older launchers is an alias.
        // Keep the original metadata until normal recovery confirms the world.
        val origin = json["origin"].asString
        val legacy = origin == "https://bkrdi.calebxzhou.cn:15566/" && cache.origin == "https://rdi.calebxzhou.cn:15566/"
        require(json["hostId"].asString == cache.hostId.toString() && json["accountId"].asString == cache.account.toString()
            && (origin == cache.origin || legacy)) { "本地房间属于其他账号或服务器" }
        return Meta(json["openedBase"].asJsonObject.asVersion(), json["lastConfirmed"].asJsonObject.asVersion(),
            State.valueOf(json["state"].asString), json.getAsJsonObject("pendingUpload")?.let {
                Pending(it["target"].asJsonObject.asVersion(), it["sha1"].asString, it["final"].asBoolean)
            })
    }

    private fun save(meta: Meta) {
        val json = JsonObject().apply {
            addProperty("hostId", cache.hostId.toString())
            addProperty("accountId", cache.account.toString())
            addProperty("origin", cache.origin)
            addProperty("state", meta.state.name)
            addProperty("updatedAtMs", System.currentTimeMillis())
            add("openedBase", meta.opened.json())
            add("lastConfirmed", meta.confirmed.json())
            meta.upload?.let { upload ->
                add("pendingUpload", JsonObject().apply {
                    add("target", upload.target.json())
                    addProperty("sha1", upload.sha)
                    addProperty("final", upload.final)
                })
            }
        }
        durable(metadata, json.toString().encodeToByteArray())
    }

    fun open(base: Version) = save(Meta(base, base, State.Hosting))
    fun failed() {
        val meta = read()
        if (meta.state == State.Hosting && meta.upload?.final != true) save(meta.copy(state = State.FinalSaveFailed))
    }

    fun stage(path: Path, target: Version, sha: String, final: Boolean) {
        val meta = read()
        check(meta.upload == null && target.sequence == meta.confirmed.sequence + 1u)
        Files.createDirectories(pending)
        FileChannel.open(path, WRITE).use { it.force(true) }
        moveAtomic(path, body)
        syncDirectory(pending)
        save(meta.copy(state = if (final) State.FinalUploadTimedOut else State.Hosting, upload = Pending(target, sha, final)))
    }

    private fun decode(pool: WorldPool, base: Manifest, upload: Pending, into: FileObjects): Envelope.Upload {
        require(base.version() == read().confirmed)
        val header = Files.newInputStream(body).buffered().use { input ->
            Envelope.decodeFrames(input, StreamType.Upload, base, HexFormat.of().parseHex(upload.sha),
                pool.store::get, into::put).getOrThrow() as Envelope.Upload
        }
        require(header.info.player == cache.account && header.delta.host == cache.hostId && header.delta.target == upload.target)
        return header
    }

    private fun confirm(pool: WorldPool, meta: Meta, clean: Boolean) {
        val upload = requireNotNull(meta.upload)
        val base = requireNotNull(pool.current()) { "本地存档基准缺失" }
        if (base.version() != upload.target) {
            val stream = decode(pool, base, upload, pool.store)
            pool.publish(stream.delta.applyTo(base).getOrThrow())
        }
        save(meta.copy(confirmed = upload.target, state = if (clean) State.Clean else State.Hosting, upload = null))
        runCatching { deleteTree(pending) }.onFailure { logger.warn("DM upload cleanup deferred", it) }
    }

    /** A tunnel can drop after the server committed a checkpoint but before our receipt arrived.
     * Only the exact staged target proves that the active world includes that version. */
    fun registrationBase(cancelled: () -> Boolean = { false }, latest: () -> Version): Version {
        val meta = read()
        if (meta.upload == null) return meta.confirmed
        return cache.access(cancelled = cancelled) { pool ->
            val current = read()
            val upload = current.upload ?: return@access current.confirmed
            val version = latest()
            pool.active()
            if (version == upload.target) confirm(pool, current, clean = false)
            read().confirmed
        }
    }

    /** Called only after the new session confirmed the old base. An interrupted periodic
     * capture can be sampled again from the running world. Only a final save is resealed. */
    internal fun discardPreviousPeriodic(meta: Meta, session: UUID, previous: UUID): Boolean {
        val upload = requireNotNull(meta.upload)
        if (upload.final || previous == session) return false
        check(meta == read())
        save(meta.copy(upload = null))
        runCatching { deleteTree(pending) }.onFailure { logger.warn("DM interrupted upload cleanup deferred", it) }
        return true
    }

    /** The old DMUP is immutable. A new tunnel changes only bytes 21..36. */
    fun submit(pool: WorldPool, client: DmHttpClient, session: UUID, retry: Boolean, clean: Boolean) {
        val meta = read()
        val upload = meta.upload ?: return
        val base = requireNotNull(pool.current())
        if (base.version() == upload.target) return confirm(pool, meta, clean)
        var file = body
        var sha = upload.sha
        if (retry) {
            val (latest, receipt, dictionary) = client.worldStatus(cache.hostId, session).getOrThrow()
            pool.active()
            if (latest == upload.target) {
                require(receipt == sha || meta.upload.final)
                return confirm(pool, meta, clean)
            }
            require(latest == meta.confirmed) { "房间存档已更新，已暂停上传" }
            val tmp = Files.createTempDirectory(dir, "check-")
            try {
                val previous = decode(pool, base, upload, FileObjects(tmp, pool.active))
                if (discardPreviousPeriodic(meta, session, previous.info.session)) return
                check(!previous.usesDictionary || dictionary) { "服务端不支持已保存的字典差量，已保留上传包" }
                if (previous.info.session != session) {
                    file = pending.resolve("retry.dmup")
                    sha = reseal(body, file, session)
                }
            } finally { deleteTree(tmp) }
        }
        pool.active()
        val uploadBytes = Files.size(file)
        val transport = cache.config.transport
        val started = System.nanoTime()
        val receipt = client.worldUpload(cache.hostId, session, file, sha).getOrThrow()
        val elapsedNanos = System.nanoTime() - started
        require(receipt == upload.target) { "房间存档回执不匹配" }
        pool.active()
        if (cache.config.transport == transport) DmUploadSpeedCache.recordUpload(cache, uploadBytes, elapsedNanos)
        pool.active()
        confirm(pool, meta, clean)
    }

    fun cleanup() {
        runCatching { DmDiskCleanup.cleanHosting(cache) }
            .onFailure { logger.warn("DM cleanup deferred until next open", it) }
    }

    private class Prompt(val choice: Choice, val meta: ByteArray, val version: Version) : RuntimeException()

    /** Release both locks during user input. Recheck authority, metadata and archive after reacquiring. */
    fun prepareWithPrompt(
        acquire: ((WorldPool, Manifest) -> Unit) -> Unit,
        choose: (Choice) -> Decision,
        notify: (String) -> Unit,
    ) {
        try {
            acquire { pool, latest ->
                prepare(pool, latest, { throw Prompt(it, Files.readAllBytes(metadata), latest.version()) }, notify)
            }
        } catch (prompt: Prompt) {
            val decision = choose(prompt.choice)
            if (decision == Decision.Cancel) throw RecoveryCancelled()
            acquire { pool, latest ->
                pool.active()
                check(latest.version() == prompt.version && Files.readAllBytes(metadata).contentEquals(prompt.meta)) {
                    "存档已变化，请重新接管"
                }
                prepare(pool, latest, {
                    check(it == prompt.choice) { "本机存档状态已变化" }
                    decision
                }, notify, expected = prompt.choice)
            }
        }
    }

    /** Invoked with an offline lease after the cache has converged to the authoritative version. */
    fun prepare(
        pool: WorldPool, latest: Manifest, choose: (Choice) -> Decision, notify: (String) -> Unit,
        expected: Choice? = null,
    ) {
        fun confirmChoice(choice: Choice): Decision {
            pool.active()
            val decision = choose(choice)
            if (decision == Decision.Cancel) throw RecoveryCancelled()
            check(decision == Decision.UseHost || decision == when (choice) {
                Choice.CompleteUpload -> Decision.RestoreUpload
                Choice.DamagedWorld -> Decision.RescueLocal
                Choice.PreserveLocal -> Decision.UseHost
            }) { "恢复选项与本机存档状态不符" }
            pool.active()
            return decision
        }
        val id = latest.version()
        if (!Files.notExists(dir, NOFOLLOW_LINKS)) {
            DmDiskCleanup.checkTree(dir)
            if (Files.isDirectory(world)) check(!DirectoryLock.isLocked(world)) { "房间存档正由其他游戏进程使用" }
            val meta = if (Files.isRegularFile(metadata)) read() else null
            check(meta == null || meta.confirmed.sequence <= id.sequence) { "本地存档版本比房间新，已停止以保留进度" }
            pool.active()
            when {
                meta == null && Files.list(dir).use { paths -> paths.allMatch { it.fileName.toString() == "opening" } } ->
                    deleteTree(dir)
                meta?.state == State.Clean && meta.upload == null && Files.notExists(pending, NOFOLLOW_LINKS) ->
                    DmDiskCleanup.cleanHosting(cache)
                meta?.upload?.final == true && meta.upload.target == id -> deleteTree(dir)
                meta != null && meta.confirmed == id && meta.state == State.FinalUploadTimedOut && meta.upload?.final == true -> {
                    val scratch = Files.createTempDirectory(dir, "recover-")
                    val previous = scratch.resolve("previous")
                    var installed = false
                    try {
                        val overlay = FileObjects(scratch.resolve("objects"), pool.active)
                        val verified = runCatching { decode(pool, latest, meta.upload, overlay) }
                            .onFailure { logger.warn("DM pending upload did not verify", it) }
                        pool.active()
                        check(expected == null || verified.isSuccess) { "本机上传包已变化" }
                        if (verified.isSuccess && expected == null) {
                            DmIpc.inspect(cache, meta, Files.size(body))
                            pool.active()
                        }
                        if (verified.isSuccess && confirmChoice(Choice.CompleteUpload) == Decision.RestoreUpload) {
                            val target = verified.getOrThrow().delta.applyTo(latest).getOrThrow()
                            val fresh = scratch.resolve("world")
                            materialize(target, fresh, pool.store, overlay, pool.active)
                            DmWorldCache.removeLevelPlayer(fresh).getOrThrow()
                            pool.active()
                            if (Files.exists(world)) moveAtomic(world, previous)
                            moveAtomic(fresh, world)
                            save(meta.copy(opened = id))
                            installed = true
                            return
                        }
                        if (verified.isFailure) notify("上次待上传的存档未通过检查，已保留本地存档并改用云端存档。")
                    } finally {
                        if (installed || Files.notExists(previous)) deleteTree(scratch)
                    }
                    pool.active()
                    DmDiskCleanup.rescue(cache, pool.active)
                }
                else -> {
                    val recoverable = meta?.confirmed == id && Files.isRegularFile(world.resolve("level.dat"))
                    check(expected == null || recoverable) { "本机存档已变化" }
                    if (recoverable && confirmChoice(Choice.DamagedWorld) == Decision.RescueLocal) {
                        val data = DmNbtIo.readCompressed(world.resolve("level.dat"), DmWorldDataCapture.MAX_LEVEL_DATA_BYTES)
                        require(data.contains("Data", 10))
                        pool.active()
                        DmWorldCache.removeLevelPlayer(world).getOrThrow()
                        val local = requireNotNull(meta)
                        // A new session recaptures periodic changes from the rescued world.
                        // The verified remote base is still current, so no old periodic body is needed.
                        if (local.upload?.final == false) {
                            DmDiskCleanup.archivePeriodic(cache, pool.active)
                            pool.active()
                            open(id)
                        } else {
                            save(local.copy(opened = id, state = State.Hosting))
                        }
                        return
                    }
                    pool.active()
                    DmDiskCleanup.rescue(cache, pool.active)
                    notify("已保留上次的本地存档，本次使用云端存档。")
                }
            }
        }
        Files.createDirectories(dir)
        val fresh = dir.resolve("opening")
        materialize(latest, fresh, pool.store, active = pool.active)
        DmWorldCache.removeLevelPlayer(fresh).getOrThrow()
        pool.active()
        moveAtomic(fresh, world)
        open(id)
    }

    companion object {
        internal fun reseal(original: Path, target: Path, session: UUID): String {
            val digest = MessageDigest.getInstance("SHA-1")
            Files.newInputStream(original).buffered().use { input ->
                java.security.DigestOutputStream(Files.newOutputStream(target).buffered(), digest).use { out ->
                    out.write(input.readNBytes(21).also { require(it.size == 21) })
                    input.skipNBytes(16)
                    out.write(encoded(16) { uuid(session) })
                    input.copyTo(out)
                }
            }
            return HexFormat.of().formatHex(digest.digest())
        }
    }
}
