@file:OptIn(kotlin.uuid.ExperimentalUuidApi::class)

package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Mode
import calebxzau.rdi.mc.client.syncchunk.SyncChunkRequestError
import calebxzau.rdi.mc.dm.DmBridge
import com.google.gson.JsonParser
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import net.minecraft.client.Minecraft
import net.minecraft.client.multiplayer.ServerData
import net.minecraft.client.gui.screens.DisconnectedScreen
import net.minecraft.network.Connection
import net.minecraft.network.chat.Component
import org.slf4j.LoggerFactory
import java.lang.management.ManagementFactory
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.CancellationException
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.TimeUnit

/**
 * A player connected to someone else's DM room. While connected it reports how well this
 * machine could host the room; when the connection drops unexpectedly it starts a takeover.
 */
object DmParticipantSession {
    private val logger = LoggerFactory.getLogger(DmParticipantSession::class.java)
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    private const val REPORT_INTERVAL_MILLIS = 5 * 60 * 1000L

    data class Participant(val hostId: UUID, val config: DmConfig, val candidateId: UUID)

    private data class Expected(
        val hostId: UUID,
        val config: DmConfig,
        val address: String,
        var joinTicket: String?,
        val downloadBps: Long?,
        val serverData: ServerData? = null,
    )

    private var expected: Expected? = null
    private var active: Session? = null
    private var pendingTakeover: Session? = null
    private var helloTicket: String? = null
    @Volatile private var startupMillis: Long? = null

    /** Called on the client thread right before connecting to a DM room at [address]. */
    @Synchronized
    fun expect(hostId: UUID, config: DmConfig, address: String, joinTicket: String, downloadBps: Long?) {
        discardPending()
        helloTicket = null
        expected = Expected(hostId, config, address, joinTicket, downloadBps)
    }

    /** The 1.20.1 login listener owns the ticket together with its exact server data. */
    @Synchronized
    internal fun expect(target: DmJoinTarget, serverData: ServerData) {
        discardPending()
        helloTicket = null
        expected = Expected(target.hostId, target.config, target.address, null, target.downloadBps, serverData)
    }

    /**
     * A connection to [address] is starting. Any other server must never see a ticket: it would
     * fail on the extra bytes, and a ticket works only once anyway.
     */
    @JvmStatic
    @Synchronized
    fun onConnecting(address: String?) {
        discardPending()
        val joining = expected?.takeIf { address != null && it.address == address && it.joinTicket != null }
        expected = joining
        helloTicket = joining?.joinTicket
        joining?.joinTicket = null
    }

    /** The join ticket for the hello packet being written, handed out once. */
    @JvmStatic
    @Synchronized
    fun takeHelloTicket(): String? {
        val ticket = helloTicket
        helloTicket = null
        return ticket
    }

    /** The DM room about to be joined at [address], if any; its chunk cache is kept apart from other worlds. */
    @Synchronized
    fun expectedHostId(address: String?): UUID? = expected?.takeIf { address != null && it.address == address }?.hostId

    /** A cancelled login can return to the title before the hello packet was written. */
    @Synchronized
    fun onTitle() {
        expected = null
        helloTicket = null
        discardPending()
        if (DmPrefetchMode.requested) stop()
    }

    /** Game start to the first title screen; a proxy for how long this machine takes to load the modpack's world. */
    fun recordStartup() {
        if (startupMillis != null) return
        startupMillis = runCatching { System.currentTimeMillis() - ManagementFactory.getRuntimeMXBean().startTime }
            .getOrElse { error ->
                logger.warn("Cannot measure game startup time", error)
                null
            }?.takeIf { it > 0 }
        // Taken before any server connection replaces the synced registries with that server's.
        runCatching { DmModFingerprints.registries() }
            .onFailure { error -> logger.error("Cannot read the registry fingerprint", error) }
    }

    internal fun candidateMetrics(candidate: UUID, downloadBps: Long? = null) = buildJsonObject {
        val runtime = Runtime.getRuntime()
        put("candidateId", candidate.toString())
        startupMillis?.let { put("startupMs", it) }
        put("maxMemoryBytes", runtime.maxMemory())
        put("cpuCores", runtime.availableProcessors())
        put("registryFingerprint", DmModFingerprints.registries().overall)
        downloadBps?.let { put("downloadBps", it) }
    }

    @Synchronized
    fun onLoggingIn(minecraft: Minecraft, connection: Connection) {
        if (minecraft.connection?.connection !== connection) return
        val joining = expected?.takeIf { it.joinTicket == null && helloTicket == null }
        expected = null
        helloTicket = null
        discardPending()
        active?.cancel()
        active = null
        // A failed DM connection must not activate a later login that never sent this ticket.
        if (joining == null || minecraft.isLocalServer || minecraft.currentServer?.ip != joining.address) return
        if (joining.serverData != null && !DmGame.signedIn(minecraft, joining.serverData)) return
        val participant = Participant(joining.hostId, joining.config, UUID.fromString(kotlin.uuid.Uuid.generateV7().toString()))
        if (DmPrefetchMode.requested) {
            try {
                DmAutoOpenService.validatePrefetch(joining.config, joining.hostId)
            } catch (error: IllegalArgumentException) {
                logger.warn(DmPrefetchMode.GUEST_ONLY, error)
                minecraft.gui.setOverlayMessage(Component.literal(DmPrefetchMode.GUEST_ONLY), false)
                return
            }
        }
        val account = minecraft.dmAccountId()
        val ipc = runCatching { DmIpc.enter(account, joining.config, joining.hostId, DmIpc.Phase.Guest) }
            .getOrElse { error ->
                logger.warn("Cannot start DM session for {}", joining.hostId, error)
                connection.disconnect(Component.literal(error.message ?: "无法开始DM会话"))
                return
            }
        val session = Session(participant, minecraft, connection, account, ipc)
        active = session
        try {
            session.start(joining.downloadBps)
        } catch (error: Throwable) {
            active = null
            session.cancel()
            logger.error("Failed to start DM background tasks for {}", joining.hostId, error)
        }
    }

    @Synchronized
    fun onLoggingOut(minecraft: Minecraft, connection: Connection?) {
        val session = active ?: return
        if (connection != null && session.connection !== connection) return
        active = null
        session.cancel(keepIpc = DmIpc.launcherWriter && !DmPrefetchMode.requested)
        if (DmPrefetchMode.requested) return
        pendingTakeover = session
        // The disconnect screen is set after this event. A new connection invalidates this queued check.
        minecraft.tell {
            synchronized(this) {
                if (pendingTakeover !== session) return@tell
                pendingTakeover = null
                if (minecraft.screen is DisconnectedScreen) session.beginTakeover() else session.cancel()
            }
        }
    }

    private fun discardPending() {
        pendingTakeover?.cancel()
        pendingTakeover = null
    }

    @Synchronized
    fun stop() {
        expected = null
        helloTicket = null
        discardPending()
        active?.cancel()
        active = null
    }

    private class Session(
        val participant: Participant,
        private val minecraft: Minecraft,
        val connection: Connection,
        account: UUID,
        private val ipc: DmBridge.Session,
    ) {
        private val cache by lazy {
            DmWorldCache(minecraft.gameDirectory.toPath(), participant.hostId, participant.config, account)
        }
        private val trial = if (DmPrefetchMode.requested) DmIpc.prefetch(ipc, participant.candidateId) else null
        @Volatile private var cancelled = false
        private val client = DmHttpClient(participant.config, cancelled = ::stopped)
        private val samples = ArrayBlockingQueue<Long>(1)
        private var reporter: Future<*>? = null
        private var prefetch: Future<*>? = null
        private var launcherWorker: Thread? = null
        private val launcherStopped = CompletableFuture<Unit>()

        private fun stopped() = cancelled || Thread.currentThread().isInterrupted

        private fun checkFailure(error: Throwable) {
            if (stopped() || error is InterruptedException || error is CancellationException) throw error
        }

        fun start(initial: Long?) {
            if (trial != null) {
                prefetch = submit(trial::run)
                return
            }
            if (DmIpc.launcherWriter) {
                launcherWorker = Thread.ofVirtual().start {
                    try {
                        launcherLoop(initial)
                        launcherStopped.complete(Unit)
                    } catch (_: InterruptedException) {
                        // DmIpc.operation waits for cancellation to finish before returning.
                        launcherStopped.complete(Unit)
                    } catch (error: Exception) {
                        launcherStopped.completeExceptionally(error)
                        logger.error("DM launcher guest operation failed for {}", participant.hostId, error)
                        if (!cancelled) {
                            val reason = error.cause?.message ?: error.message ?: "启动器通信失败"
                            DmIpc.failure(ipc, reason)
                            minecraft.execute {
                                if (active === this) minecraft.gui.setOverlayMessage(Component.literal(reason), false)
                            }
                        }
                    }
                }
                return
            }
            prefetch = submit(::prefetchLoop)
            reporter = submit { reportLoop(initial) }
        }

        fun cancel(keepIpc: Boolean = false) {
            cancelled = true
            launcherWorker?.interrupt()
            trial?.cancel()
            prefetch?.cancel(true)
            reporter?.cancel(true)
            if (!keepIpc) DmIpc.leave(ipc)
        }

        fun beginTakeover() {
            if (DmIpc.launcherWriter) DmTakeoverService.begin(participant, ipc, launcherStopped)
            else DmTakeoverService.begin(participant)
        }

        /** The launcher serializes operations per session. A disconnect interrupts the active RPC or the delay. */
        private fun launcherLoop(initial: Long?) {
            val host = participant.hostId
            val candidate = participant.candidateId.toString()
            val metrics = candidateMetrics(participant.candidateId, initial)
            val download = buildJsonObject { put("candidateId", candidate) }
            var reportAt = System.nanoTime()
            var downloadAt = reportAt
            while (!stopped()) {
                val reporting = reportAt <= downloadAt
                TimeUnit.NANOSECONDS.sleep(minOf(reportAt, downloadAt) - System.nanoTime())
                if (stopped()) return
                val delay = try {
                    if (reporting) {
                        val report = DmIpc.operation(ipc, "dm.candidate", host, metrics)
                        val interval = report.getValue("nextAfterMs").jsonPrimitive.long
                        require(interval in 1..900_000L) { "候选上报间隔无效" }
                        interval
                    } else {
                        val sample = DmIpc.operation(ipc, "dm.prefetch", host, download, timeoutMillis = 30 * 60_000L)
                        val confirmed = JsonParser.parseString(sample.getValue("confirmed").toString()).asJsonObject
                        val poll = sample.getValue("poll").jsonPrimitive.long
                        require(poll in 30..900L) { "预下载轮询间隔无效" }
                        DmIpc.confirmed(ipc, confirmed.asVersion())
                        TimeUnit.SECONDS.toMillis((poll + kotlin.random.Random.nextLong(16)).coerceAtMost(900))
                    }
                } catch (error: DmBridge.OperationFailure) {
                    // A terminal failure released the launcher task. A communication failure may still hold the lock.
                    if (stopped()) return
                    logger.warn("DM launcher guest operation failed for {}", host, error)
                    DmIpc.failure(ipc, error.message ?: "后台房间操作失败")
                    if (error.reason in setOf("ClientAhead", "NotMember", "HostNotFound", "MembershipRevoked")) return
                    60_000L
                }
                val next = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(delay)
                if (reporting) reportAt = next else downloadAt = next
            }
        }

        private fun submit(task: () -> Unit): Future<*> = executor.submit worker@{
            try {
                if (!stopped()) task()
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            } catch (_: CancellationException) {
                logger.debug("DM background task cancelled for {}", participant.hostId)
            } catch (error: Throwable) {
                if (stopped()) return@worker
                logger.error("DM background task failed for {}", participant.hostId, error)
                if (trial != null) {
                    trial.cancel()
                    val reason = error.cause?.message ?: error.message ?: "启动器通信超时"
                    DmIpc.failure(ipc, reason)
                    minecraft.execute {
                        if (active === this) minecraft.gui.setOverlayMessage(
                            Component.literal("房间预下载失败，$reason"), false,
                        )
                    }
                }
            }
        }

        private fun prefetchLoop() {
            while (!stopped()) {
                val poll = try {
                    val sample = cache.sync(client, participant.candidateId, Mode.Prefetch, ::stopped) { _, latest ->
                        DmIpc.confirmed(ipc, latest.version())
                    }
                    if (stopped()) return
                    sample.speed?.let { samples.offer(it) }
                    sample.poll
                } catch (error: Exception) {
                    checkFailure(error)
                    logger.warn("DM background sync paused", error)
                    DmIpc.failure(ipc, error.message ?: "后台存档同步失败")
                    if (error is SyncChunkRequestError &&
                        error.reason in setOf("ClientAhead", "NotMember", "HostNotFound", "MembershipRevoked")) return
                    60
                }
                if (stopped()) return
                TimeUnit.SECONDS.sleep((poll + kotlin.random.Random.nextInt(16)).coerceAtMost(900).toLong())
            }
        }

        private fun reportLoop(initial: Long?) {
            var downloadBps = initial
            val uploadBps = DmUploadSpeedCache(cache).resolve(::stopped) { client.measureUploadBps() }.getOrElse { error ->
                checkFailure(error)
                logger.warn("DM upload speed test failed", error)
                null
            }
            while (!stopped()) {
                val rttMs = client.measureRttMillis().getOrElse { error ->
                    checkFailure(error)
                    logger.warn("DM latency measurement failed", error)
                    null
                }
                if (stopped()) return
                samples.poll()?.let { downloadBps = it }
                val runtime = Runtime.getRuntime()
                val metrics = DmCandidateMetrics(
                    startupMillis, runtime.maxMemory(), runtime.availableProcessors(), rttMs, downloadBps, uploadBps,
                    DmModFingerprints.registries().overall,
                )
                if (stopped()) return
                client.reportCandidate(participant.hostId, participant.candidateId, metrics)
                    .onSuccess { logger.info("Reported DM takeover metrics for {}: {}", participant.hostId, metrics) }
                    .onFailure { error ->
                        checkFailure(error)
                        logger.warn("Failed to report DM takeover metrics for {}", participant.hostId, error)
                    }
                if (stopped()) return
                samples.poll(REPORT_INTERVAL_MILLIS, TimeUnit.MILLISECONDS)?.let { downloadBps = it }
            }
        }
    }
}
