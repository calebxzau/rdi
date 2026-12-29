@file:OptIn(kotlin.uuid.ExperimentalUuidApi::class)

package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import calebxzau.rdi.mc.client.syncchunk.SyncChunkService
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import net.minecraft.client.Minecraft
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.chat.Component
import net.minecraft.server.MinecraftServer
import net.minecraft.server.level.ServerLevel
import net.minecraft.server.level.ServerPlayer
import net.minecraft.world.level.ChunkPos
import net.minecraft.world.level.storage.LevelResource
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
    private val MARK_REFRESH_NANOS = TimeUnit.SECONDS.toNanos(5)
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
        val ipc: DmBridge.Session,
    ) {
        val root: Path = owner.getWorldPath(LevelResource.ROOT).toAbsolutePath().normalize()
        val session = DmStrictCaptureGuard.begin(owner)
        @Volatile var confirmed = DmConfirmedColumns()
        val cache = DmWorldCache(Minecraft.getInstance().gameDirectory.toPath(), hostId, config, playerId)
        @Volatile var recovering = false
        var uploadDictionary: Boolean? = null
        @Volatile var paused = false
        @Volatile var worker: Thread? = null
        @Volatile var selected: List<SyncChunkKey>? = null
        @Volatile var syncChunkCount: Int? = null
        @Volatile var intervalNanos = config.worldSyncIntervalNanos
        var nextDue = System.nanoTime()
        @Volatile var preparation = if (System.getProperty("rdi.dm.terrainCache", "true").toBoolean()) DmCapturePlatform.terrainPreparation() else null
        val invalidateTerrain = AtomicBoolean()
        @Volatile var running: Job? = null
        @Volatile var status = "等待首次世界同步"
        val alerts = DmCheckpointAlerts(playerId)
        var confirmedAt: Long? = null
        var lastSuccess: String? = null
        var lastError: String? = null
        @Volatile var lastPauseMs: Long? = null
        var lowPauseCount = 0
        var firstCapture = true
        val players = DmPlayerPositions()
        /** Taken while players are still online, for the checkpoint after the world's last save. */
        @Volatile var finalKeep: Set<SyncChunkKey>? = null
        @Volatile var finalRefreshNanos = 0L
    }

    private class Job(
        val binding: Binding,
        val saveTasks: CompletableFuture<Void>?,
        val keep: Set<SyncChunkKey>,
        val tick: DmTickCapture? = null,
        val finalDeadline: Long? = null,
    ) {
        val cancelled = AtomicBoolean(false)
    }

    /** [mods] go into every checkpoint so the room keeps the fingerprint of whoever hosts it. */
    internal fun begin(
        hostId: UUID, sessionId: UUID, owner: IntegratedServer, config: DmConfig, mods: DmModFingerprint,
        playerId: UUID, ipc: DmBridge.Session,
    ) {
        synchronized(monitor) {
            val previous = binding
            previous?.let { retire(it) }
            val created = Binding(++generation, owner, hostId, sessionId, config, mods, playerId, ipc)
            if (previous?.owner === owner && previous.hostId == hostId) created.selected = previous.selected
            preloadCapture()
            created.players.load(created.root)
                .onSuccess { count -> logger.info("Loaded {} saved DM player positions", count) }
                .onFailure { error -> logger.error("Failed to load saved DM player positions", error) }
            check(created.root == created.cache.world) { "只能同步房间副本" }
            val pending = if (DmIpc.launcherWriter) {
                checkNotNull(DmIpc.confirmed(ipc)) { "启动器尚未确认房间存档" }
                null
            } else {
                val meta = created.cache.session.read()
                DmIpc.confirmed(ipc, meta.confirmed)
                meta.upload
            }
            created.recovering = pending != null
            binding = created
            owner.execute { if (binding === created) refreshProtection(owner) }
            if (pending != null) executor.submit {
                created.worker = Thread.currentThread()
                runCatching {
                    created.cache.access(cancelled = { binding !== created || created.paused }) { pool ->
                        created.cache.session.submit(pool, DmHttpClient(config), sessionId, retry = true, clean = false)
                        if (created.cache.session.read().confirmed == pending.target) {
                            confirmed(created, pending.target, "版本${pending.target.sequence}")
                        }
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
            current.syncChunkCount = null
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

    fun snapshot(hostId: UUID, sessionId: UUID): DmCheckpointStatus? = synchronized(monitor) {
        binding?.takeIf { it.hostId == hostId && it.sessionId == sessionId }?.snapshot()
    }

    private fun Binding.snapshot() = DmCheckpointStatus(
        status, syncChunkCount, confirmedAt?.let { TimeUnit.NANOSECONDS.toSeconds(System.nanoTime() - it) },
        TimeUnit.NANOSECONDS.toSeconds(intervalNanos), lastError,
    )

    fun status(): String = synchronized(monitor) { formatStatus(binding) }

    fun status(hostId: UUID, sessionId: UUID?): String = synchronized(monitor) {
        formatStatus(binding?.takeIf { it.hostId == hostId && it.sessionId == sessionId })
    }

    private fun formatStatus(current: Binding?): String {
        if (current == null) return "世界同步：未运行"
        val snapshot = current.snapshot()
        val count = snapshot.syncChunkCount?.toString() ?: "未加载"
        val age = snapshot.secondsSinceConfirmation?.let { "${it}秒前" } ?: "本次连接尚未确认"
        val pause = current.lastPauseMs?.let { "${it}毫秒" } ?: "未测量"
        val success = current.lastSuccess?.let { "，最近成功：$it" } ?: ""
        val error = current.lastError?.let { "，错误：$it" } ?: ""
        return "世界同步：${snapshot.status}，已标记区块$count，最近确认：$age，间隔${snapshot.intervalSeconds}秒，暂停$pause${success}${error}"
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
            runCatching { checkNotNull(current.selected) { "尚未取得标记列表" } }
        } else {
            SyncChunkService.backupSnapshot(current.owner, current.hostId, current.sessionId).map { it.chunks }
        }
        if (selection.isFailure) current.syncChunkCount = null
        return selection.map { chunks ->
            current.selected = chunks
            if (!current.paused) current.syncChunkCount = chunks.size
            DmCheckpointKeepSet.build(chunks, current.players.all())
        }
    }

    /** Server thread, before players are saved and removed: the chunks the final checkpoint keeps. */
    fun prepareFinal(owner: IntegratedServer) {
        val current = binding?.takeIf { it.owner === owner } ?: return
        current.session.health.stopping = true
        val started = System.nanoTime()
        val refresh = if (current.paused) Result.success(Unit) else SyncChunkService.refreshForFinal(owner, 3_000)
        current.finalRefreshNanos = System.nanoTime() - started
        refresh.mapCatching { keepSet(current).getOrThrow() }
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
        val current = binding?.takeIf { it.owner === owner } ?: return DmIpc.progress("finished", "unknown")
        // Charge the extra roster read to the network budget, excluding Minecraft's local save.
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(FINAL_CHECKPOINT_MILLIS) - current.finalRefreshNanos
        var outcome = "failed"
        try {
            DmIpc.progress("final_sync", remainingMs = TimeUnit.NANOSECONDS.toMillis(deadline - System.nanoTime()).coerceAtLeast(0))
            // Let the previous upload settle before building the final archive.
            while ((current.running != null || current.recovering) && System.nanoTime() < deadline) Thread.sleep(50)
            check(current.running == null && !current.recovering) { "上次同步尚未完成" }
            val saveTasks = DmSaveTasks.pending(owner)
            val keep = current.finalKeep
            val result = current.session.health.finalResult(saveTasks, deadline, keep)
            check(result == FinalSaveResult.Success) { "最终保存失败，保留上次同步的世界 ($result)" }
            val job = Job(current, saveTasks, checkNotNull(keep) { "标记列表不可用" }, finalDeadline = deadline)
            synchronized(monitor) { current.running = job }
            current.status = "正在上传最终存档"
            logger.info("Uploading the final DM checkpoint for {} before going offline", current.hostId)
            outcome = "unknown"
            val upload = executor.submit { runJob(job) }
            try {
                upload.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
                outcome = "confirmed"
            } catch (_: TimeoutException) {
                job.cancelled.set(true)
                upload.cancel(true)
                throw TimeoutException("退出同步超时")
            }
        } catch (error: Throwable) {
            if (current.running == null && !current.recovering) runCatching {
                if (DmIpc.launcherWriter) {
                    val left = TimeUnit.NANOSECONDS.toMillis(deadline - System.nanoTime())
                    if (left > 0) DmIpc.operation(current.ipc, "dm.saveFailed", current.hostId, timeoutMillis = left)
                } else {
                    current.cache.session.failed()
                }
            }.onFailure { logger.warn("Cannot mark failed DM save", it) }
            logger.error("The final DM checkpoint for {} failed", current.hostId, error)
            DmIpc.failure(current.ipc, error.message ?: "最终存档同步失败")
            showDmWorldSaveFailure(
                Component.literal("房间退出存档同步未确认"),
                Component.literal("请保留本地世界，重新开房前核对存档进度"),
            )
        } finally {
            DmIpc.progress("finished", outcome)
            stop(owner)
        }
    }

    fun onChunkUnload(level: ServerLevel, pos: ChunkPos) {
        val current = binding?.takeIf { it.owner === level.server } ?: return
        if (current.owner.isSameThread) {
            current.preparation?.cache?.evict(SyncChunkKey(level.dimension().location().toString(), pos.x, pos.z))
        } else {
            current.invalidateTerrain.set(true)
        }
    }

    /** NeoForge may fire SERVER_DATA_LOAD on the client thread. */
    fun invalidateTerrain() {
        binding?.invalidateTerrain?.set(true)
    }

    private fun defer(current: Binding, reason: String) {
        val now = System.nanoTime()
        current.status = reason
        current.nextDue = now + DmWorldSyncTiming.KEEP_SET_RETRY_NANOS
        send(current, current.alerts.deferred(now, reason))
    }

    private fun retryAfterFailure(current: Binding, error: Exception) {
        finishFailure(current, error)
        current.nextDue = System.nanoTime() + DmWorldSyncTiming.KEEP_SET_RETRY_NANOS
    }

    private fun readScope(current: Binding): Set<SyncChunkKey>? {
        val keep = keepSet(current).getOrElse { error ->
            logger.debug("DM checkpoint waiting for the sync chunk list", error)
            defer(current, "标记列表暂不可用")
            return null
        }
        current.session.keep = keep
        return keep
    }

    fun onServerTickPost(server: MinecraftServer) {
        val current = binding ?: return
        if (current.paused || server !== current.owner || current.owner.isStopped || current.session.health.stopping) return
        val prep = current.preparation
        if (current.invalidateTerrain.getAndSet(false)) prep?.cache?.clear()
        if (current.running != null || current.recovering) return
        val now = System.nanoTime()
        val due = current.nextDue
        // Poll while idle and require a read started after this checkpoint became due.
        val fresh = SyncChunkService.refreshSince(current.owner, if (now >= due) due else now - MARK_REFRESH_NANOS)
        if (now < due && !current.alerts.waitingForSlots && prep?.inWindow(now, due) != true) return
        if (current.owner.allLevels.any { it.noSave }) {
            if (now >= due || current.alerts.waitingForSlots) {
                prep?.finish()
                defer(current, "自动保存已关闭")
            }
            return
        }
        if (current.alerts.waitingForSlots) {
            // Observe every tick between retries so a brief release resets the player's 30-second timer.
            val players = try {
                DmSnapshotMemoryCapture.temporarySlotBlockers(current.owner)
            } catch (error: Exception) {
                retryAfterFailure(current, error)
                return
            }
            send(current, current.alerts.observe(now, players))
            current.status = if (players.isEmpty()) "等待重新同步" else DmSnapshotMemoryCapture.slotMessage(players)
            if (now < due) return
        }
        if (now >= due && !fresh) return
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
                if (now >= due) current.status = "正在准备已标记区块"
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
            if (wait.players.isEmpty()) {
                defer(current, "区块仍在加载、卸载或保存中")
                return
            }
            current.status = wait.message.orEmpty()
            send(current, current.alerts.observe(saveStarted, wait.players))
            current.nextDue = System.nanoTime() + DmWorldSyncTiming.KEEP_SET_RETRY_NANOS
            return
        } catch (error: Exception) {
            retryAfterFailure(current, error)
            return
        }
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
            checkActive(job)
            job.saveTasks?.get(DmWorldSyncTiming.SAVE_WAIT_NANOS, TimeUnit.NANOSECONDS)
            checkActive(job)
            if (DmIpc.launcherWriter) {
                runLauncherJob(job)
                return
            }
            val client = DmHttpClient(current.config)
            cache.access(cancelled = { job.cancelled.get() || binding !== current }) { pool ->
                val session = cache.session
                val pending = session.read().upload
                if (pending != null) {
                    check(!current.paused) { "断线前的上传尚未确认，已保留上传包及本地世界" }
                    session.submit(pool, client, current.sessionId, retry = true, clean = false)
                    if (session.read().confirmed == pending.target) confirmed(current, pending.target, "版本${pending.target.sequence}")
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
                    val final = job.tick == null
                    // A first save during shutdown must not spend its deadline on capability discovery.
                    if (!final && current.uploadDictionary == null) {
                        current.uploadDictionary = client.worldStatus(current.hostId, current.sessionId)
                            .map { it.uploadDictionary }
                            .getOrElse { error ->
                                logger.warn("DM checkpoint capability lookup failed", error)
                                null
                            }
                    }
                    checkActive(job)
                    val sha = builder.upload(info, archive, pool, current.uploadDictionary == true)
                    val bytes = Files.size(archive)
                    checkActive(job)
                    session.stage(archive, builder.target.version(), sha, final)
                    check(!current.paused) { "连接中断，已保留完整退出存档，重新开房时可恢复" }
                    DmTransferRetry.run({ job.cancelled.get() || binding !== current }) { retry ->
                        checkActive(job)
                        session.submit(pool, client, current.sessionId, retry = retry, clean = final)
                    }
                    check(session.read().confirmed == builder.target.version()) { "存档上传尚未确认" }
                    current.confirmed = DmConfirmedColumns(job.tick?.cutoff ?: 0L, builder.hashes, job.tick?.disk.orEmpty())
                    confirmed(current, builder.target.version(), "版本${builder.target.sequence}，${bytes}字节")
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

    private fun runLauncherJob(job: Job) {
        val current = job.binding
        val deadline = job.finalDeadline
        if (!DmIpc.launcherTunnel || deadline == null) {
            captureForLauncher(job, current.sessionId)
            return
        }
        // During shutdown the client thread can be blocked on the integrated
        // server. Re-read the launcher's binding on this worker, under the
        // original final deadline. Only a new registration permits recapture.
        var attempted: UUID? = null
        var failure: Exception? = null
        while (true) {
            checkActive(job)
            val left = TimeUnit.NANOSECONDS.toMillis(deadline - System.nanoTime())
            if (left <= 0) throw TimeoutException("退出同步超时")
            val status = DmLauncherTunnel.status(current.ipc, current.hostId, left)
            when (status["state"].asString) {
                "Final" -> {
                    DmIpc.confirmed(current.ipc, status.getAsJsonObject("confirmed").asVersion())
                    return
                }
                "Ready" -> {
                    val gateway = UUID.fromString(status["sessionId"].asString)
                    if (gateway == attempted) throw checkNotNull(failure)
                    attempted = gateway
                    val base = status.getAsJsonObject("confirmed").asVersion()
                    if (DmIpc.confirmed(current.ipc) != base) {
                        current.confirmed = DmConfirmedColumns()
                        DmIpc.confirmed(current.ipc, base)
                    }
                    try {
                        captureForLauncher(job, gateway)
                        return
                    } catch (error: Exception) {
                        failure = error
                        logger.warn("Checking DM registration after interrupted final capture", error)
                    }
                }
                "Busy", "Retry", "Starting" -> Unit
                else -> throw failure ?: IllegalStateException("房间连接已关闭")
            }
            Thread.sleep(50)
        }
    }

    private fun captureForLauncher(job: Job, gateway: UUID) {
        val current = job.binding
        val cache = current.cache
        fun active() {
            checkActive(job)
            check((!current.paused || job.finalDeadline != null && DmIpc.launcherTunnel) && !current.ipc.ended.isDone) { "启动器或网关通信已中断" }
            check(job.finalDeadline == null || System.nanoTime() < job.finalDeadline) { "退出同步超时" }
        }
        active()
        while (true) {
            val version = checkNotNull(DmIpc.confirmed(current.ipc)) { "缺少已确认存档基准" }
            DmLauncherCapture(
                current.ipc, cache.dm.parent.parent, cache, version, gateway, job.finalDeadline, ::active,
            ).use { capture ->
                val updated = capture.begin()
                if (updated != null) {
                    active()
                    current.confirmed = DmConfirmedColumns()
                    confirmed(current, updated, "版本${updated.sequence}")
                    // Never reuse slots selected against the previous base. A periodic
                    // tick must be captured again. The final save reads the saved world.
                    if (job.tick != null) {
                        current.nextDue = System.nanoTime()
                        return
                    }
                } else {
                    val meta = current.mods?.toJson()?.toString()?.encodeToByteArray() ?: byteArrayOf()
                    val (receipt, hashes) = capture.capture(
                        current.root, job.keep, job.tick, current.confirmed.hashes, current.session.health,
                        meta, System.currentTimeMillis(),
                    )
                    active()
                    current.confirmed = DmConfirmedColumns(job.tick?.cutoff ?: 0L, hashes, job.tick?.disk.orEmpty())
                    confirmed(current, receipt.confirmed, "版本${receipt.confirmed.sequence}")
                    return
                }
            }
        }
    }

    private fun checkActive(job: Job) {
        check(!job.cancelled.get() && binding === job.binding && !Thread.currentThread().isInterrupted) { "世界同步已取消" }
    }

    private fun confirmed(current: Binding, version: Version, details: String) {
        synchronized(monitor) {
            if (binding !== current || current.paused) return
            current.confirmedAt = System.nanoTime()
            current.lastSuccess = details
            DmIpc.confirmed(current.ipc, version)
            current.lastError = null
            current.status = "世界已同步"
        }
        onActiveServer(current) { current.alerts.confirmed() }
    }

    private fun finishFailure(current: Binding, error: Throwable) {
        logger.error("DM世界checkpoint失败", error)
        val reason = error.message?.takeIf { it.isNotBlank() } ?: error.javaClass.simpleName
        synchronized(monitor) {
            if (binding !== current || current.paused) return
            current.lastError = reason
            DmIpc.failure(current.ipc, reason)
            current.status = "世界同步失败"
        }
        onActiveServer(current) { current.alerts.failure(System.nanoTime(), reason.take(120)) }
    }

    private fun onActiveServer(current: Binding, messages: () -> Map<UUID, String>) {
        current.owner.execute {
            if (binding === current && !current.paused && !current.session.health.stopping) {
                send(current, messages())
            }
        }
    }

    private fun send(current: Binding, messages: Map<UUID, String>) {
        if (binding !== current || current.paused) return
        for ((playerId, message) in messages) {
            current.owner.playerList.getPlayer(playerId)?.sendSystemMessage(Component.literal(message))
        }
    }
}
