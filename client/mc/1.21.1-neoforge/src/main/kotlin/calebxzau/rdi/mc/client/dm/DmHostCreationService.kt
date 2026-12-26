package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.client.mixin.AccessorIOUtilities
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import com.google.gson.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import net.minecraft.client.gui.screens.GenericMessageScreen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.gui.screens.worldselection.WorldOpenFlows
import net.minecraft.world.level.storage.LevelStorageSource
import net.minecraft.client.Minecraft
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.chat.Component
import net.minecraft.world.level.storage.LevelResource
import org.slf4j.LoggerFactory
import java.nio.file.Files
import java.nio.file.Path
import java.util.UUID
import java.util.concurrent.CancellationException
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

object DmHostCreationService {
    private val logger = LoggerFactory.getLogger(DmHostCreationService::class.java)
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    @Volatile private var job: Job? = null

    private class Job(
        val minecraft: Minecraft,
        val server: IntegratedServer,
        val root: Path,
        val config: DmConfig,
        val name: String,
        val pack: DmPackContext,
        val screen: DmHostCreationScreen,
        val mods: DmModFingerprint,
        val ipc: DmBridge.Session,
    ) {
        val cancelled = AtomicBoolean(false)
        @Volatile var processing = true
        @Volatile var uploadStarted = false
        @Volatile var worker: Thread? = null
        @Volatile var createdHost: UUID? = null
        val requestId = newCycle()
        var receipt: DmReceipt? = null
        var fullCopy: Path? = null
    }

    fun create(): Result<Unit> {
        if (DmPrefetchMode.requested) return Result.failure(IllegalStateException(DmPrefetchMode.GUEST_ONLY))
        val pack = DmPackContext.fromSystemProperty().getOrElse { return Result.failure(it) }
        if (job != null) return Result.failure(IllegalStateException("正在创建房间"))
        val minecraft = Minecraft.getInstance()
        if (!minecraft.hasSingleplayerServer() || minecraft.player == null) {
            return Result.failure(IllegalStateException("请先进入单人世界"))
        }
        val server = minecraft.getSingleplayerServer()
            ?: return Result.failure(IllegalStateException("找不到当前单人世界服务器"))
        if (server.isPublished) {
            return Result.failure(IllegalStateException("世界已开放联机，无法使用原版暂停创建房间"))
        }
        val config = DmConfig.fromSystemProperty().getOrElse { return Result.failure(it) }
            ?: return Result.failure(IllegalStateException("未配置房间服务"))
        // LevelResource.ROOT is "."; resolve it before choosing a sibling staging directory.
        val root = runCatching { server.getWorldPath(LevelResource.ROOT).toRealPath() }
            .getOrElse { return Result.failure(IllegalStateException("无法定位当前世界目录", it)) }
        if (root.startsWith(minecraft.gameDirectory.toPath().toAbsolutePath().normalize().resolve("rdi/dm/hosting")))
            return Result.failure(IllegalStateException("当前已在房间副本中"))
        val name = DmPackContext.defaultHostName(minecraft.user.name, pack.modpackName)
        val mods = runCatching { DmModFingerprints.local(server) }
            .getOrElse { error ->
                logger.error("Failed to read the mod fingerprint for a new DM host", error)
                return Result.failure(IllegalStateException("无法读取当前的Mod列表", error))
            }
        if (job != null) return Result.failure(IllegalStateException("正在创建房间"))
        val ipc = runCatching { DmIpc.enter(minecraft.user.profileId, config, null, DmIpc.Phase.Creating) }
            .getOrElse { return Result.failure(it) }
        // Opening the pause screen itself triggers an autosave before the explicit flush.
        DmStrictCaptureGuard.begin(server)
        val next = Job(minecraft, server, root, config, name, pack, DmHostCreationScreen(), mods, ipc)
        job = next
        DmHostCreationScreen.update("正在准备", 0f, true, null)
        minecraft.setScreen(next.screen)
        executor.submit { run(next) }
        return Result.success(Unit)
    }

    fun isRunning(): Boolean = job != null

    fun canRetry(): Boolean = DmIpc.launcherWriter && job?.let {
        !it.processing && it.uploadStarted && !it.ipc.ended.isDone
    } == true

    fun retry() {
        val current = job ?: return
        if (!canRetry()) return
        current.processing = true
        current.cancelled.set(false)
        DmIpc.phase(current.ipc, DmIpc.Phase.Creating)
        DmHostCreationScreen.update("正在核对原建房请求", 0f, true, current.createdHost, pauseWorld = false)
        executor.submit {
            current.worker = Thread.currentThread()
            try {
                installLauncherCopy(current)
            } catch (error: Throwable) {
                logger.error("DM creation retry failed", error)
                showFailure(current, "建房请求核对失败：${error.message ?: "未知错误"}", current.createdHost, error)
            } finally {
                current.worker = null
                current.processing = false
            }
        }
    }

    fun cancel(): Boolean {
        val current = job ?: return false
        if (!current.processing) return false
        current.cancelled.set(true)
        if (current.uploadStarted) current.worker?.interrupt()
        val message = if (current.uploadStarted) "上传已开始，取消后创建结果可能未知；不会自动重试" else "正在取消创建"
        showProgress(message, 0f, false)
        return true
    }

    fun onTick() {
        val current = job ?: return
        if (!current.processing || current.cancelled.get() || current.createdHost != null) return
        if (current.minecraft.getSingleplayerServer() !== current.server ||
            current.minecraft.screen !== current.screen || current.server.isPublished
        ) {
            cancel()
        }
    }

    fun returnToWorld() {
        val current = job ?: return
        current.minecraft.execute {
            if (job === current) {
                job = null
                DmIpc.leave(current.ipc)
                current.minecraft.setScreen(null)
            }
        }
    }

    private fun run(current: Job) {
        var staging: DmDiskCleanup.Workspace? = null
        current.worker = Thread.currentThread()
        try {
            val pauseDeadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(15)
            while (!current.minecraft.isPaused || !serverPauseState(current)) {
                check(!current.cancelled.get()) { "已取消房间创建" }
                check(current.minecraft.getSingleplayerServer() === current.server) { "已离开原世界" }
                check(System.nanoTime() < pauseDeadline) { "等待世界暂停超时" }
                Thread.sleep(25)
            }
            checkCurrentWorld(current)
            val dm = current.minecraft.gameDirectory.toPath().toAbsolutePath().normalize().resolve("rdi/dm")
            Files.createDirectories(dm)
            val account = current.minecraft.user.profileId
            if (!DmIpc.launcherWriter) DmDiskCleanup.sweep(dm, current.config, account)
            val bytes = Files.walk(current.root).use { paths ->
                paths.filter { Files.isRegularFile(it) }.mapToLong { Files.size(it) }.sum()
            }
            check(Files.getFileStore(dm).usableSpace >= bytes + bytes / 5 + (512L shl 20)) { "磁盘剩余空间不足，无法保留原世界副本" }
            showProgress("正在保存世界", 0f, true)
            val saved = CompletableFuture<CompletableFuture<Void>>()
            val guard = checkNotNull(DmStrictCaptureGuard.session(current.server))
            val deadline = System.nanoTime() + TimeUnit.MINUTES.toNanos(2)
            current.server.execute {
                try {
                    check(!current.cancelled.get() && DmStrictCaptureGuard.session(current.server) === guard)
                    check(current.server.saveEverything(false, true, true)) { "世界保存失败" }
                    saved.complete(AccessorIOUtilities.`rdi$getSaveDataTasks`())
                } catch (error: Throwable) {
                    saved.completeExceptionally(error)
                }
            }
            val result = guard.health.saveResult(saved.get(2, TimeUnit.MINUTES), deadline)
            check(result == FinalSaveResult.Success) { "建房保存失败：$result" }
            check(!current.cancelled.get()) { "已取消房间创建" }
            checkCurrentWorld(current)

            val player = requireNotNull(current.minecraft.player)
            val pos = player.chunkPosition()
            val center = SyncChunkKey(player.level().dimension().location().toString(), pos.x, pos.z)
            fun active() { if (current.cancelled.get()) throw CancellationException() }
            showProgress("正在准备房间存档", 0f, true)
            val keep = DmCheckpointKeepSet.build(emptySet(), listOf(center))
            val capturedAt = System.currentTimeMillis()
            val meta = JsonObject().apply {
                addProperty("name", current.name)
                addProperty("hostPlayerId", account.toString())
                addProperty("modpackId", current.pack.modpackId.toString())
                addProperty("packVer", current.pack.packVer)
                if (current.pack.source == "v2") {
                    addProperty("modpackSource", current.pack.source)
                    addProperty("modpackVersionId", requireNotNull(current.pack.modpackVersionId).toString())
                    addProperty("modpackRevId", requireNotNull(current.pack.modpackRevId))
                }
                addProperty("createRequestId", current.requestId.toString())
                addProperty("capturedAtMs", capturedAt)
                add("modFingerprint", current.mods.toJson())
            }
            if (DmIpc.launcherWriter) {
                val game = dm.parent.parent
                val capture = DmLauncherCapture(current.ipc, game, null, null, null, null, ::active)
                capture.use {
                    check(it.begin() == null)
                    current.receipt = it.capture(
                        current.root, keep, null, emptyMap(), null, meta.toString().encodeToByteArray(), capturedAt,
                    ) {
                        showProgress("正在保留完整本机副本", 0f, true)
                        val copy = Files.createDirectory(game.resolve("dm-create-copy-${current.requestId}"))
                        current.fullCopy = copy
                        val world = copy.resolve(DmWorldCache.WORLD_NAME)
                        copyOriginal(current.root, world, ::active)
                        DmWorldCache.removeLevelPlayer(world).getOrThrow()
                        checkCurrentWorld(current)
                        active()
                        current.uploadStarted = true
                        showProgress("正在上传房间存档", 0f, true)
                    }.first
                }
                installLauncherCopy(current)
                return
            }
            val lease = DmDiskCleanup.create(dm)
            staging = lease
            val workspace = lease.path
            val archive = workspace.resolve("initial.dmin")
            val builder = DmWorldBuilder(workspace, null, ::active)
            builder.capture(current.root, keep, null, emptyMap())
            meta.addProperty("capturedAtMs", builder.time)
            builder.initial(meta.toString().encodeToByteArray(), archive)
            val copy = workspace.resolve("copy")
            showProgress("正在保留完整本机副本", 0f, true)
            copyOriginal(current.root, copy, ::active)
            DmWorldCache.removeLevelPlayer(copy).getOrThrow()
            checkCurrentWorld(current)
            active()
            lease.beforeUpload()
            current.uploadStarted = true
            val (id, version) = DmHttpClient(current.config).createWorld(archive, current.cancelled::get) { sent, total ->
                active()
                showProgress("正在上传房间存档", sent.toFloat() / total, true)
            }.getOrThrow()
            current.createdHost = id
            val cache = DmWorldCache(current.minecraft.gameDirectory.toPath(), id, current.config, account)
            cache.access(cancelled = { current.cancelled.get() }) { pool ->
                val manifest = builder.target.copy(host = id)
                require(manifest.version() == version)
                pool.stage(manifest)
                Files.newInputStream(archive).buffered().use { input ->
                    Envelope.decodeFrames(input, StreamType.Initial, null, null, { error("初始存档不能依赖旧数据") },
                        pool.store::put).getOrThrow()
                }
                pool.publish(manifest)
                check(!Files.exists(cache.directory))
                Files.createDirectories(cache.directory)
                moveAtomic(copy, cache.world)
                cache.session.open(version)
                syncDirectory(cache.directory.parent)
                lease.installed()
            }
            finishCreated(current, cache, version)
        } catch (error: CancellationException) {
            finishCancelled(current)
        } catch (error: Throwable) {
            if (current.cancelled.get()) {
                finishCancelled(current)
                return
            }
            logger.error("Failed to create DM host", error)
            val uncertainty = if (current.uploadStarted && current.createdHost == null) {
                "；创建结果可能未知，不会自动重试"
            } else {
                ""
            }
            val message = "房间创建失败：${error.message ?: "未知错误"}${uncertainty}"
            if (current.createdHost == null && !(DmIpc.launcherWriter && current.uploadStarted)) {
                finishWithoutHost(current, message)
            } else {
                showFailure(current, message, current.createdHost, error)
            }
        } finally {
            DmStrictCaptureGuard.end(current.server)
            runCatching { staging?.close() }.onFailure { logger.warn("DM creation workspace cleanup deferred", it) }
            if (!current.uploadStarted) current.fullCopy?.let { copy ->
                runCatching { deleteTree(copy) }.onFailure { logger.warn("Cannot remove the private DM copy", it) }
            }
            current.worker = null
            current.processing = false
        }
    }

    private fun installLauncherCopy(current: Job) {
        val request = buildJsonObject { put("requestId", current.requestId.toString()) }
        val receipt = current.receipt ?: DmReceipt.parse(
            DmIpc.operation(current.ipc, "dm.create.resume", null, request, timeoutMillis = 10 * 60_000L),
        ).also { current.receipt = it }
        current.createdHost = receipt.host
        val cache = DmWorldCache(current.minecraft.gameDirectory.toPath(), receipt.host, current.config,
            current.minecraft.user.profileId)
        current.fullCopy?.let { copy ->
            val parent = cache.dm.resolve("create-${current.requestId}")
            require(Files.isDirectory(parent, java.nio.file.LinkOption.NOFOLLOW_LINKS))
            DmWorldDataCapture.rejectWindowsReparsePoint(parent)
            val destination = parent.resolve("copy")
            check(Files.notExists(destination, java.nio.file.LinkOption.NOFOLLOW_LINKS))
            Files.move(copy, destination, java.nio.file.StandardCopyOption.ATOMIC_MOVE)
            current.fullCopy = null
        }
        val installed = DmReceipt.parse(DmIpc.operation(current.ipc, "dm.create.install", receipt.host, request))
        check(installed == receipt) { "建房安装回执不匹配" }
        finishCreated(current, cache, receipt.confirmed)
    }

    private fun finishCancelled(current: Job) {
        val hostId = current.createdHost
        when {
            DmIpc.launcherWriter && current.uploadStarted -> showFailure(
                current, "已取消建房，结果待核对。可重试原建房请求。", hostId,
            )
            hostId != null -> showFailure(current, "房间已创建。已取消切换，可从房间列表重新打开", hostId)
            current.uploadStarted -> finishWithoutHost(current, "上传已取消，创建结果可能未知；不会自动重试")
            else -> finishWithoutHost(current, "已取消房间创建")
        }
    }

    private fun serverPauseState(current: Job): Boolean {
        val result = CompletableFuture<Boolean>()
        current.server.execute { result.complete(current.server.isPaused) }
        return result.get(5, TimeUnit.SECONDS)
    }

    private fun checkCurrentWorld(current: Job) {
        val result = CompletableFuture<Boolean>()
        current.minecraft.execute {
            result.complete(
                job === current && !current.cancelled.get() &&
                    current.minecraft.getSingleplayerServer() === current.server &&
                    current.minecraft.screen === current.screen && !current.server.isPublished &&
                    current.minecraft.isPaused
            )
        }
        check(result.get(5, TimeUnit.SECONDS)) { "世界已离开暂停状态，已停止创建房间" }
    }

    internal fun copyOriginal(source: Path, copy: Path, active: () -> Unit) {
        require(!copy.toAbsolutePath().normalize().startsWith(source.toAbsolutePath().normalize()))
        Files.walk(source).use { paths ->
            paths.forEach { path ->
                active()
                DmWorldDataCapture.rejectWindowsReparsePoint(path)
                val relative = source.relativize(path)
                if (relative.toString().replace('\\', '/').lowercase() in setOf("session.lock", "rdi/host.json")) return@forEach
                require(!Files.isSymbolicLink(path)) { "原世界含符号链接，无法安全复制" }
                val dest = copy.resolve(relative)
                if (Files.isDirectory(path)) Files.createDirectories(dest) else Files.copy(path, dest)
            }
        }
    }

    private fun finishCreated(current: Job, cache: DmWorldCache, version: Version) {
        current.minecraft.execute {
            if (job !== current) return@execute
            job = null
            val mc = current.minecraft
            if (mc.getSingleplayerServer() !== current.server || current.cancelled.get()) {
                DmIpc.leave(current.ipc)
                return@execute
            }
            DmIpc.opening(current.ipc, cache.hostId, version)
            mc.level?.disconnect()
            mc.disconnect(GenericMessageScreen(Component.translatable("menu.savingLevel")))
            WorldOpenFlows(mc, LevelStorageSource.createDefault(cache.directory))
                .openWorld(DmWorldCache.WORLD_NAME) {
                    DmIpc.leave(current.ipc)
                    mc.setScreen(TitleScreen())
                }
        }
    }

    private fun finishWithoutHost(current: Job, message: String) {
        current.minecraft.execute {
            if (job !== current) return@execute
            job = null
            DmIpc.leave(current.ipc)
            if (current.minecraft.getSingleplayerServer() === current.server) {
                current.minecraft.setScreen(null)
                sendMessage(current.minecraft, message)
            }
        }
    }

    private fun sendMessage(minecraft: Minecraft, message: String) {
        minecraft.player?.displayClientMessage(Component.literal(message), false)
            ?: minecraft.gui.chat.addMessage(Component.literal(message))
    }

    private fun showProgress(message: String, progress: Float, canCancel: Boolean) {
        val current = job ?: return
        current.minecraft.execute {
            if (job === current) DmHostCreationScreen.update(message, progress, canCancel, current.createdHost)
        }
    }

    private fun showFailure(current: Job, message: String, hostId: UUID?, error: Throwable? = null) {
        if (error != null) logger.error(message, error)
        current.minecraft.execute {
            if (job === current) {
                DmIpc.failure(current.ipc, message, terminal = true)
                DmHostCreationScreen.update(message, 0f, false, hostId, pauseWorld = false)
                current.minecraft.setScreen(DmHostCreationScreen())
            }
        }
    }
}
