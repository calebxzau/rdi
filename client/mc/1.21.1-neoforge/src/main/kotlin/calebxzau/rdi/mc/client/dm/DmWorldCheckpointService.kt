@file:OptIn(kotlin.uuid.ExperimentalUuidApi::class)

package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import calebxzau.rdi.mc.client.mixin.AccessorIOUtilities
import calebxzau.rdi.mc.client.syncchunk.SyncChunkService
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.toasts.SystemToast
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.chat.Component
import net.minecraft.server.level.ServerLevel
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.level.ChunkPos
import net.minecraft.world.level.storage.LevelResource
import net.neoforged.neoforge.event.tick.ServerTickEvent
import org.slf4j.LoggerFactory
import java.nio.file.Files
import java.nio.file.Path
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicBoolean

/** Same-tick DM world checkpoint lifecycle. */
object DmWorldCheckpointService {
    private val logger = LoggerFactory.getLogger(DmWorldCheckpointService::class.java)
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    private val monitor = Any()
    private val preloadStarted = AtomicBoolean()
    /** How long saving and quitting may wait for the final checkpoint before going offline without it. */
    private const val FINAL_CHECKPOINT_MILLIS = 20_000L
    @Volatile private var binding: Binding? = null
    private var generation = 0L

    private class Binding(
        val generation: Long,
        val owner: IntegratedServer,
        val hostId: UUID,
        val sessionId: UUID,
        val config: DmConfig,
        val mods: DmModFingerprint?,
        val playerId: UUID,
    ) {
        val root: Path = owner.getWorldPath(LevelResource.ROOT).toAbsolutePath().normalize()
        val session = DmStrictCaptureGuard.begin(owner)
        @Volatile var confirmed = DmConfirmedColumns()
        val cache = DmWorldCache(Minecraft.getInstance().gameDirectory.toPath(), hostId, config, playerId)
        @Volatile var recovering = false
        @Volatile var paused = false
        @Volatile var worker: Thread? = null
        @Volatile var selected: List<SyncChunkKey>? = null
        var deferredSince: Long? = null
        var intervalNanos = config.worldSyncIntervalNanos
        var nextDue = System.nanoTime()
        @Volatile var preparation = if (System.getProperty("rdi.dm.terrainCache", "true").toBoolean()) DmTerrainPreparation() else null
        val invalidateTerrain = AtomicBoolean()
        @Volatile var running: Job? = null
        var status = "等待首次世界同步"
        var lastSuccess: String? = null
        var lastError: String? = null
        var lastPauseMs: Long? = null
        var lowPauseCount = 0
        var firstCapture = true
        val players = DmPlayerPositions()
        /** Taken while players are still online, for the checkpoint after the world's last save. */
        @Volatile var finalKeep: Set<SyncChunkKey>? = null
    }

    private class Job(val binding: Binding, val saveTasks: CompletableFuture<Void>?, val keep: Set<SyncChunkKey>, val tick: DmTickCapture? = null) { val cancelled = AtomicBoolean(false) }

    /** [mods] go into every checkpoint so the room keeps the fingerprint of whoever hosts it. */
    fun begin(hostId: UUID, sessionId: UUID, owner: IntegratedServer, config: DmConfig? = null, mods: DmModFingerprint? = null, playerId: UUID = DmModFingerprints.playerId()) {
        synchronized(monitor) {
            val previous = binding
            previous?.let { retire(it) }
            val resolved = config ?: DmConfig.fromSystemProperty().getOrElse { error -> logger.error("世界checkpoint配置无效", error); return } ?: run { logger.warn("世界checkpoint未启动：DM服务器未配置"); return }
            val created = Binding(++generation, owner, hostId, sessionId, resolved, mods, playerId)
            if (previous?.owner === owner && previous.hostId == hostId) created.selected = previous.selected
            preloadCapture()
            created.players.load(created.root)
                .onSuccess { count -> logger.info("Loaded {} saved DM player positions", count) }
                .onFailure { error -> logger.error("Failed to load saved DM player positions", error) }
            check(created.root == created.cache.world) { "只能同步房间副本" }
            created.recovering = created.cache.session.read().upload != null
            binding = created
            owner.execute { if (binding === created) refreshProtection(owner) }
            if (created.recovering) executor.submit {
                created.worker = Thread.currentThread()
                runCatching {
                    created.cache.access(cancelled = { binding !== created || created.paused }) { pool ->
                        created.cache.session.submit(pool, DmHttpClient(resolved), sessionId, retry = true, clean = false)
                    }
                }.onFailure { finishFailure(created, it) }
                created.worker = null
                created.recovering = false
            }
        }
    }

    /** No binding reference is captured, and the first checkpoint never waits for this job. */
    internal fun preloadCapture() {
        if (!preloadStarted.compareAndSet(false, true)) return
        executor.execute {
            runCatching { DmTickCapture.preload() }
                .onFailure { error -> logger.warn("DM capture preload failed", error) }
        }
    }

    fun pause(owner: IntegratedServer, reason: String = "DM连接中断") {
        synchronized(monitor) {
            val current = binding?.takeIf { it.owner === owner } ?: return
            current.paused = true
            retire(current)
            current.status = "已暂停：$reason"
        }
    }

    fun stop(owner: IntegratedServer? = null) {
        synchronized(monitor) { val current = binding ?: return; if (owner != null && current.owner !== owner) return; binding = null; retire(current); current.status = "已停止" }
    }

    /** A retired job must leave any unconfirmed DMUP intact. */
    private fun retire(current: Binding) {
        current.preparation = null
        current.running?.cancelled?.set(true)
        // Virtual threads are never reused. Never cancel a replacement session by cache path.
        current.worker?.interrupt()
    }

    fun status(): String {
        val current = binding ?: return "世界同步：未运行"
        val interval = current.intervalNanos / DmWorldSyncTiming.NANOS_PER_SECOND
        val pause = current.lastPauseMs?.toString() ?: "未测量"
        val success = current.lastSuccess?.let { "，最近成功：$it" } ?: ""
        val error = current.lastError?.let { "，错误：$it" } ?: ""
        return "世界同步：${current.status}，间隔${interval}秒，暂停${pause}毫秒${success}${error}"
    }

    fun onPlayerLoggedOut(player: ServerPlayer) {
        val current = binding?.takeIf { it.owner === player.server } ?: return
        current.players.update(player)
        refreshProtection(current.owner)
    }

    /** Called on the integrated server thread, including immediately after an acknowledged edit. */
    fun refreshProtection(owner: IntegratedServer) {
        val current = binding?.takeIf { it.owner === owner } ?: return
        keepSet(current).onSuccess { current.session.keep = it }.onFailure {
            // Before the first list arrives retain previous protection, including offline players.
            current.session.keep = current.session.keep + DmCheckpointKeepSet.build(emptyList(), current.players.all())
        }
    }

    /** The chunks this checkpoint keeps; fails while the sync chunk list is unavailable, so nothing is cleared by mistake. */
    private fun keepSet(current: Binding): Result<Set<SyncChunkKey>> {
        current.owner.playerList.players.forEach(current.players::update)
        val selection = if (current.paused) {
            runCatching { checkNotNull(current.selected) { "尚未取得同步区块列表" } }
        } else {
            SyncChunkService.backupSnapshot(current.owner, current.hostId, current.sessionId).map { it.chunks }
        }
        return selection.map { chunks ->
            current.selected = chunks
            DmCheckpointKeepSet.build(chunks, current.players.all())
        }
    }

    /** Server thread, before players are saved and removed: the chunks the final checkpoint keeps. */
    fun prepareFinal(owner: IntegratedServer) {
        val current = binding?.takeIf { it.owner === owner } ?: return
        current.session.health.stopping = true
        keepSet(current)
            .onSuccess { keep ->
                current.session.keep = keep
                current.finalKeep = keep
            }
            .onFailure { error -> logger.warn("No final DM checkpoint for {}: the sync chunk list is unavailable", current.hostId, error) }
    }

    /**
     * Server thread, after the world's last save and before the host goes offline: uploads what changed
     * since the last checkpoint, so whoever takes over does not lose it. Saving and quitting waits for
     * this at most [FINAL_CHECKPOINT_MILLIS]; on failure the room keeps the previous checkpoint.
     */
    fun runFinal(owner: IntegratedServer) {
        val current = binding?.takeIf { it.owner === owner } ?: return
        try {
            val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(FINAL_CHECKPOINT_MILLIS)
            // Let the previous upload settle before building the final archive.
            while ((current.running != null || current.recovering) && System.nanoTime() < deadline) Thread.sleep(50)
            check(current.running == null && !current.recovering) { "上次同步尚未完成" }
            val saveTasks = AccessorIOUtilities.`rdi$getSaveDataTasks`()
            val result = current.session.health.finalResult(saveTasks, deadline)
            check(result == FinalSaveResult.Success) { "最终保存失败，保留上次同步的世界 ($result)" }
            val keep = checkNotNull(current.finalKeep) { "同步区块列表不可用" }
            val job = Job(current, saveTasks, keep)
            synchronized(monitor) { current.running = job }
            current.status = "正在上传最终存档"
            logger.info("Uploading the final DM checkpoint for {} before going offline", current.hostId)
            val upload = executor.submit { runJob(job) }
            try {
                upload.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
            } catch (_: TimeoutException) {
                job.cancelled.set(true)
                upload.cancel(true)
                throw TimeoutException("退出同步超时")
            }
        } catch (error: Throwable) {
            if (current.running == null && !current.recovering) runCatching { current.cache.session.failed() }
                .onFailure { logger.warn("Cannot mark failed DM save", it) }
            logger.error("The final DM checkpoint for {} failed", current.hostId, error)
            val client = Minecraft.getInstance()
            client.execute {
                SystemToast.add(
                    client.toasts, SystemToast.SystemToastId.WORLD_ACCESS_FAILURE,
                    Component.literal("房间退出存档同步未确认"),
                    Component.literal("请保留本地世界，重新开房前核对存档进度"),
                )
            }
        } finally {
            stop(owner)
        }
    }

    fun onChunkUnload(level: ServerLevel, pos: ChunkPos) {
        val current = binding?.takeIf { it.owner === level.server } ?: return
        if (current.owner.isSameThread) {
            current.preparation?.cache?.remove(SyncChunkKey(level.dimension().location().toString(), pos.x, pos.z))
        } else {
            current.invalidateTerrain.set(true)
        }
    }

    /** NeoForge may fire SERVER_DATA_LOAD on the client thread. */
    fun invalidateTerrain() {
        binding?.invalidateTerrain?.set(true)
    }

    private fun readScope(current: Binding): Set<SyncChunkKey>? {
        val keep = keepSet(current).getOrElse { error ->
            current.status = "世界同步等待同步区块列表"
            current.lastError = error.message ?: "同步区块列表不可用"
            current.nextDue = System.nanoTime() + DmWorldSyncTiming.KEEP_SET_RETRY_NANOS
            return null
        }
        current.session.keep = keep
        return keep
    }

    fun onServerTickPost(event: ServerTickEvent.Post) {
        val current = binding ?: return
        if (current.paused || event.server !== current.owner || current.owner.isStopped || current.session.health.stopping) return
        val prep = current.preparation
        if (current.invalidateTerrain.getAndSet(false)) prep?.cache?.clear()
        if (current.running != null || current.recovering) return
        val now = System.nanoTime()
        val due = current.nextDue
        if (now < due && prep?.inWindow(now, due) != true) return
        if (current.owner.allLevels.any { it.noSave }) {
            if (now >= due) {
                prep?.finish()
                current.nextDue = DmWorldSyncTiming.nextDue(due, now, current.intervalNanos)
                current.status = "世界同步暂停：自动保存已关闭"
            }
            return
        }
        if (prep != null) {
            if (prep.needsScope(now, due)) {
                // An unavailable speculative scope must never move a periodic deadline.
                val scope = if (now < due) {
                    keepSet(current).getOrElse { error ->
                        logger.debug("DM terrain preparation using the last known selection", error)
                        current.session.keep
                    }
                } else readScope(current) ?: return
                prep.start(now, due, scope)
                if (now >= due) current.status = "正在准备同步区块"
            }
            if (!prep.ready(now, due) { prep.prepare(current.owner, it) }) return
            prep.finish()
        }
        if (binding !== current || current.paused) return
        // Players may have moved or changed their selection since the preparation pass.
        val keep = readScope(current) ?: return
        current.nextDue = DmWorldSyncTiming.nextDue(due, now, current.intervalNanos)
        val saveStarted = System.nanoTime()
        prep?.cache?.beginCapture(keep)
        val tick = try {
            DmTickCapture.capture(
                current.owner, DmSnapshotArchive.columns(keep), executor,
                current.confirmed, prep?.cache,
            )
        } catch (wait: DmSnapshotMemoryCapture.Deferred) {
            val since = current.deferredSince ?: saveStarted.also { current.deferredSince = it }
            current.status = if (saveStarted - since >= 30_000_000_000L && wait.blockers.isEmpty())
                "等待玩家关闭临时槽位以完成存档同步" else "正在等待世界保存"
            current.nextDue = System.nanoTime() + DmWorldSyncTiming.KEEP_SET_RETRY_NANOS
            return
        } catch (error: Exception) {
            finishFailure(current, error)
            current.nextDue = System.nanoTime() + DmWorldSyncTiming.KEEP_SET_RETRY_NANOS
            return
        }
        current.deferredSince = null
        val pauseMs = (System.nanoTime() - saveStarted) / 1_000_000L
        current.lastPauseMs = pauseMs
        if (prep != null) logger.debug("DM terrain cache hit {} palettes, {} bytes retained", prep.cache.hits(), prep.cache.bytes())
        val previousLow = current.lowPauseCount
        current.lowPauseCount = if (pauseMs < DmWorldSyncTiming.PAUSE_BUDGET_MILLIS / 2) previousLow + 1 else 0
        // The JVM's first pass includes class loading and JIT work. A cold sample
        // alone should not double the rollback window for everyone in the host.
        if (!current.firstCapture) {
            current.intervalNanos = DmWorldSyncTiming.adaptInterval(current.intervalNanos, pauseMs, previousLow)
        }
        current.firstCapture = false
        val job = Job(current, tick.tasks, keep, tick)
        synchronized(monitor) {
            if (binding !== current || current.paused) return
            current.running = job
        }
        current.nextDue = saveStarted + current.intervalNanos
        current.status = "正在保存世界"
        executor.execute { runJob(job) }
    }

    private fun runJob(job: Job) {
        val current = job.binding
        val started = System.nanoTime()
        val cache = current.cache
        current.worker = Thread.currentThread()
        try {
            val client = DmHttpClient(current.config)
            checkActive(job)
            job.saveTasks?.get(DmWorldSyncTiming.SAVE_WAIT_NANOS, TimeUnit.NANOSECONDS)
            checkActive(job)
            cache.access(cancelled = { job.cancelled.get() || binding !== current }) { pool ->
                val session = cache.session
                if (session.read().upload != null) {
                    check(!current.paused) { "断线前的上传尚未确认，已保留上传包及本地世界" }
                    session.submit(pool, client, current.sessionId, retry = true, clean = false)
                    current.confirmed = DmConfirmedColumns()
                    // Reused slots were chosen against the old base. Recapture before any further delta.
                    if (job.tick != null) {
                        current.nextDue = System.nanoTime()
                        return@access
                    }
                }
                val base = requireNotNull(pool.current()) { "房间存档缓存需要修复，请重新打开房间" }
                require(base.version() == session.read().confirmed)
                val workspace = Files.createTempDirectory(cache.directory, "capture-")
                try {
                    val builder = DmWorldBuilder(workspace, base, pool.active)
                    builder.capture(current.root, job.keep, job.tick, current.confirmed.hashes, current.session.health)
                    val archive = workspace.resolve("upload.dmup")
                    val info = UploadInfo(current.sessionId, current.playerId, builder.time.toULong(),
                        current.mods?.toJson()?.toString()?.encodeToByteArray() ?: byteArrayOf())
                    val sha = builder.upload(info, archive, pool)
                    val bytes = Files.size(archive)
                    checkActive(job)
                    val final = job.tick == null
                    session.stage(archive, builder.target.version(), sha, final)
                    check(!current.paused) { "连接中断，已保留完整退出存档，重新开房时可恢复" }
                    var attempt = 0
                    while (true) {
                        checkActive(job)
                        try {
                            session.submit(pool, client, current.sessionId, retry = attempt > 0, clean = final)
                            break
                        } catch (e: Exception) {
                            checkActive(job)
                            if (++attempt >= DmWorldSyncTiming.MAX_UPLOAD_ATTEMPTS) throw e
                            logger.warn("Retrying DM upload after lost acknowledgement", e)
                            Thread.sleep(attempt * 500L)
                        }
                    }
                    current.confirmed = DmConfirmedColumns(job.tick?.cutoff ?: 0L, builder.hashes, job.tick?.disk.orEmpty())
                    current.lastSuccess = "版本${builder.target.sequence}，${bytes}字节"
                    current.lastError = null
                    current.status = "世界已同步"
                    logger.info("DM world {} sequence {} uploaded {} bytes in {} ms", current.hostId,
                        builder.target.sequence, bytes, (System.nanoTime() - started) / 1_000_000L)
                } finally {
                    deleteTree(workspace)
                }
                if (job.tick == null) session.cleanup()
            }
        } catch (error: Throwable) {
            finishFailure(current, error)
            if (job.tick == null) throw error
        } finally {
            current.worker = null
            synchronized(monitor) { if (current.running === job) current.running = null }
        }
    }

    private fun checkActive(job: Job) {
        check(!job.cancelled.get() && binding === job.binding && !Thread.currentThread().isInterrupted) { "世界同步已取消" }
    }

    private fun finishFailure(current: Binding, error: Throwable) { current.lastError = error.message ?: error::class.simpleName ?: "未知错误"; current.status = "世界同步失败"; logger.error("DM世界checkpoint失败", error) }
}
