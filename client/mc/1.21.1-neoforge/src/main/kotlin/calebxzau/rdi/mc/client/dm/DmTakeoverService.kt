@file:OptIn(kotlin.uuid.ExperimentalUuidApi::class)

package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.client.syncchunk.SyncChunkRequestError
import calebxzau.rdi.mc.client.dm.v3.Version
import com.google.gson.JsonParser
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import net.minecraft.client.Minecraft
import net.minecraft.client.gui.screens.DisconnectedScreen
import net.minecraft.client.gui.screens.GenericMessageScreen
import net.minecraft.client.gui.screens.Screen
import net.minecraft.client.gui.screens.TitleScreen
import net.minecraft.client.gui.screens.worldselection.WorldOpenFlows
import net.minecraft.network.chat.Component
import net.minecraft.world.level.storage.LevelStorageSource
import org.slf4j.LoggerFactory
import java.nio.file.Path
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicLong

/**
 * Takes over a DM room after its host went offline: the best placed participant (chosen by
 * the master) downloads the latest checkpoint and opens it as a singleplayer world, which then
 * hosts the room through the normal [DmHostService] path; everyone else reconnects. A room nobody
 * hosts any more can also be taken over from the join screen, see [beginManual].
 */
object DmTakeoverService {
    private val logger = LoggerFactory.getLogger(DmTakeoverService::class.java)
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    /** Long enough for a host that saves and quits to upload its final checkpoint first. */
    private const val OFFLINE_WAIT_MILLIS = 60_000L
    /**
     * The gateway reports a crashed host after dropping its guests, and a host that silently lost its
     * network after 20s, dropping the guests first too; a failed report is retried 10s later.
     */
    internal const val ONLINE_GRACE_MILLIS = 30_000L
    private const val POLL_MILLIS = 1_000L
    private const val NEW_HOST_POLL_MILLIS = 2_000L
    private const val NEW_HOST_WAIT_MILLIS = 5 * 60_000L
    private const val RENEW_INTERVAL_MILLIS = 10_000L
    private const val HOSTING_START_MILLIS = 5 * 60_000L
    private const val MAX_CLAIM_FAILURES = 10
    private const val LEAVE_WORLD_MILLIS = 5 * 60_000L
    private const val CHECKING_TITLE = "与房主的连接已中断"
    private const val OFFLINE_TITLE = "房主已离线"

    enum class Step { WaitForHost, Claim, Reconnect, Abort }

    /**
     * After the disconnect: only an offline host is worth taking over. An "Online" answer may
     * just mean the host's offline report has not arrived yet, so it only counts after [ONLINE_GRACE_MILLIS].
     */
    internal fun afterDisconnect(host: DmHostInfo, elapsedMillis: Long): Step = when (host.state) {
        "Online" -> if (elapsedMillis < ONLINE_GRACE_MILLIS) Step.WaitForHost else Step.Abort
        "Offline" -> Step.Claim
        else -> Step.WaitForHost
    }

    /** The join screen offers a manual takeover only while the master reports the host offline. */
    internal fun canStartManually(host: DmHostInfo): Boolean = host.state == "Offline"

    /** After losing the election: reconnect once the new host is up, or claim again if the winner gave up. */
    internal fun whileOthersTakeOver(host: DmHostInfo): Step = when {
        host.state == "Online" && host.gamePort != null -> Step.Reconnect
        host.state == "Offline" && host.takeover == null -> Step.Claim
        else -> Step.WaitForHost
    }

    /** [parent] is set for a manual takeover: its screen is already shown and returns there. */
    private class Flow(
        val generation: Long,
        val participant: DmParticipantSession.Participant,
        val ipc: DmBridge.Session,
        val parent: Screen? = null,
    ) {
        @Volatile var back: Screen? = parent
        @Volatile var attempt: Attempt? = null
        @Volatile var finished = false
        var launcherWorker: Future<*>? = null
    }

    private enum class HostingResult { Ready, Failed, ClaimRefused }

    /** One granted claim; a player that loses it can be elected again with a new one. */
    private class Attempt(val claimId: UUID) {
        val hosting = CompletableFuture<HostingResult>()
        val leftWorld = CompletableFuture<Unit>()
        /** From here on only the gateway decides: the master also drops the claim once hosting starts. */
        @Volatile var opening = false
        @Volatile var claimLost = false
    }

    private val generation = AtomicLong()
    @Volatile private var flow: Flow? = null
    @Volatile var status: String = ""
        private set
    @Volatile var title: String = OFFLINE_TITLE
        private set

    /** True when the takeover screen should offer "back" rather than "cancel". */
    val isFinished: Boolean get() = flow?.finished ?: true

    val canRetryLaunch: Boolean get() {
        val current = flow ?: return false
        return current.finished && current.participant.hostId == DmAutoOpenService.launch?.id
    }

    fun retryLaunch(parent: Screen) {
        if (!canRetryLaunch) return
        cancel()
        DmAutoOpenService.launch?.screen(parent)?.let(Minecraft.getInstance()::setScreen)
    }

    /** True while this player hosts [hostId] because it won an election, not because it chose to. */
    fun isAutomatic(hostId: UUID): Boolean = flow?.let { it.parent == null && it.participant.hostId == hostId } ?: false

    /** The claim the gateway must see for this player to host [hostId], if this player was elected. */
    fun claimFor(hostId: UUID): UUID? = flow?.takeIf { it.participant.hostId == hostId }?.attempt?.claimId

    internal fun ipcSession(hostId: UUID): DmBridge.Session? =
        flow?.takeIf { it.participant.hostId == hostId && !it.finished }?.ipc

    /** Client thread, while the disconnect screen is up: the takeover screen replaces it at once. */
    internal fun begin(
        participant: DmParticipantSession.Participant,
        guest: DmBridge.Session? = null,
        guestStopped: CompletableFuture<Unit>? = null,
    ) {
        if (DmPrefetchMode.requested) return
        cancel()
        val current = if (guest != null) {
            DmIpc.phase(guest, DmIpc.Phase.Recovering, expected = DmIpc.Phase.Guest)
            Flow(generation.incrementAndGet(), participant, guest)
        } else newFlow(participant, null)
        flow = current
        title = CHECKING_TITLE
        status = "正在确认房主状态…"
        logger.info("Lost the connection to DM host {}; checking whether it went offline", participant.hostId)
        showScreen(current)
        start(current, guestStopped)
    }

    /** Takes over a room nobody hosts, chosen on the join screen; client thread only. */
    fun beginManual(hostId: UUID, config: DmConfig, parent: Screen) {
        if (DmPrefetchMode.requested) return
        cancel()
        val candidateId = UUID.fromString(kotlin.uuid.Uuid.generateV7().toString())
        val current = runCatching {
            newFlow(DmParticipantSession.Participant(hostId, config, candidateId), parent)
        }.getOrElse { error ->
            logger.warn("Cannot start DM takeover for {}", hostId, error)
            Minecraft.getInstance().setScreen(DisconnectedScreen(
                parent, Component.literal("接管失败"), Component.literal(error.message ?: "无法开始DM会话"),
            ))
            return
        }
        flow = current
        title = DmAutoOpenService.launch?.takeIf { it.id == hostId }?.label ?: OFFLINE_TITLE
        status = "房间还没开放，正在为你打开…"
        logger.info("Taking over offline DM host {} from the join screen", hostId)
        Minecraft.getInstance().setScreen(DmTakeoverScreen(parent))
        start(current)
    }

    private fun start(current: Flow, guestStopped: CompletableFuture<Unit>? = null) {
        if (DmIpc.launcherWriter) {
            current.launcherWorker = executor.submit { runLauncher(current, guestStopped) }
        } else {
            executor.submit { run(current) }
        }
    }

    private fun newFlow(participant: DmParticipantSession.Participant, parent: Screen?): Flow {
        val account = Minecraft.getInstance().user.profileId
        val ipc = DmIpc.enter(account, participant.config, participant.hostId, DmIpc.Phase.Recovering)
        return Flow(generation.incrementAndGet(), participant, ipc, parent)
    }

    /** Stops the takeover and gives up the claim, if this player holds one. */
    fun cancel() {
        val current = flow ?: return
        flow = null
        generation.incrementAndGet()
        current.launcherWorker?.cancel(true)
        if (!DmHostService.ownsIpcSession(current.ipc)) DmIpc.leave(current.ipc)
        current.attempt?.let { attempt ->
            attempt.hosting.complete(HostingResult.Failed)
            attempt.leftWorld.complete(Unit)
            if (DmIpc.launcherWriter) return
            executor.submit {
                DmHttpClient(current.participant.config).releaseTakeover(current.participant.hostId, attempt.claimId)
                    .onFailure { error -> logger.warn("Failed to release DM takeover claim", error) }
            }
        }
    }

    fun onHostingReady(hostId: UUID) = completeHosting(hostId, HostingResult.Ready)

    fun onHostingFailed(hostId: UUID) = completeHosting(hostId, HostingResult.Failed)

    /** The gateway refused this player's claim, so another player may be hosting or about to. */
    fun onClaimRefused(hostId: UUID) = completeHosting(hostId, HostingResult.ClaimRefused)

    private fun completeHosting(hostId: UUID, result: HostingResult) {
        flow?.takeIf { it.participant.hostId == hostId }?.attempt?.hosting?.complete(result)
    }

    private fun isCurrent(current: Flow): Boolean = flow === current && generation.get() == current.generation

    private fun runLauncher(current: Flow, guestStopped: CompletableFuture<Unit>?) {
        val participant = current.participant
        val host = participant.hostId
        try {
            guestStopped?.get()
            if (!isCurrent(current)) return
            if (current.parent != null) {
                val metrics = DmParticipantSession.candidateMetrics(participant.candidateId)
                DmIpc.operation(current.ipc, "dm.candidate", host, metrics)
            }
            var manual = current.parent != null
            while (isCurrent(current)) {
                status = "正在确认接管资格并同步存档…"
                val result = DmIpc.operation(current.ipc, "dm.takeover", host, buildJsonObject {
                    put("candidateId", participant.candidateId.toString())
                    put("manual", manual)
                }, timeoutMillis = 30 * 60_000L)
                when (val state = result.getValue("state").jsonPrimitive.content) {
                    "Reconnect" -> return reconnect(current)
                    "Incompatible" -> {
                        val detail = modDifference(DmHttpClient(participant.config), host)
                        return finish(current, "你的Mod和房间不一致，不能接管房间。$detail")
                    }
                    "RecoveryChoice", "Ready" -> {
                        val ready = if (state == "RecoveryChoice") confirmLauncherRecovery(current, result) else result
                        if (!isCurrent(current)) return
                        if (ready.getValue("state").jsonPrimitive.content == "Cancelled") {
                            return returnAfterCancellation(current)
                        }
                        if (!openLauncherWorld(current, ready)) return
                        // The gateway refused this claim. Let the launcher wait for the other player or reapply.
                        manual = true
                    }
                    else -> error("启动器返回了未知的接管状态")
                }
            }
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        } catch (error: Exception) {
            if (!isCurrent(current)) return
            logger.error("Launcher takeover failed for {}", host, error)
            runCatching { releaseLauncher(current) }
                .onFailure { logger.warn("Cannot release the launcher takeover claim for {}", host, it) }
            val message = if (error is RecoveryTimedOut) {
                "等了2分钟还没选择存档，已暂停进入。存档没有改动，请重新进入并选择存档。"
            } else "接管失败：${error.cause?.message ?: error.message ?: "未知错误"}"
            finish(current, message)
        }
    }

    private fun confirmLauncherRecovery(current: Flow, result: JsonObject): JsonObject {
        val option = DmWorldSession.Choice.valueOf(result.getValue("choice").jsonPrimitive.content)
        val decision = chooseRecovery(current, option) { !isCurrent(current) }
        return DmIpc.operation(current.ipc, "dm.takeover.confirm", current.participant.hostId, buildJsonObject {
            put("decision", decision.name)
            put("confirmed", result.getValue("confirmed"))
        }, timeoutMillis = 30 * 60_000L)
    }

    internal data class ReadyWorld(val claim: UUID, val version: Version)

    private fun readyWorld(host: UUID, result: JsonObject): ReadyWorld {
        val reply = JsonParser.parseString(result.toString()).asJsonObject
        check(reply["state"].asString == "Ready") { "启动器未确认接管资格" }
        check(reply["world"].asString == "rdi/dm/hosting/$host/${DmWorldCache.WORLD_NAME}") { "托管世界路径不符" }
        return ReadyWorld(UUID.fromString(reply["claimId"].asString), reply.getAsJsonObject("confirmed").asVersion())
    }

    internal fun verifyLauncherWorld(host: UUID, result: JsonObject, verify: (UUID) -> JsonObject): ReadyWorld {
        val ready = readyWorld(host, result)
        check(readyWorld(host, verify(ready.claim)) == ready) { "开档前接管资格或存档版本已变化" }
        return ready
    }

    private fun openLauncherWorld(current: Flow, result: JsonObject): Boolean {
        val host = current.participant.hostId
        val directory = Minecraft.getInstance().gameDirectory.toPath().toAbsolutePath().normalize()
            .resolve("rdi/dm/hosting/$host")
        val ready = verifyLauncherWorld(host, result) { claim ->
            DmIpc.operation(current.ipc, "dm.takeover.verify", host, buildJsonObject {
                put("claimId", claim.toString())
            })
        }
        if (!isCurrent(current)) return false
        DmIpc.confirmed(current.ipc, ready.version)
        val attempt = Attempt(ready.claim)
        current.attempt = attempt
        return when (openClaimedWorld(current, attempt, directory)) {
            HostingResult.ClaimRefused -> {
                releaseLauncher(current)
                status = "接管资格已失效，正在重新申请…"
                isCurrent(current)
            }
            HostingResult.Failed -> {
                releaseLauncher(current)
                finish(current, "无法开始托管房间")
                false
            }
            else -> false
        }
    }

    private fun releaseLauncher(current: Flow) {
        if (!isCurrent(current) || DmHostService.ownsIpcSession(current.ipc)) return
        current.attempt = null
        DmIpc.operation(current.ipc, "dm.takeover.release", current.participant.hostId)
    }

    private fun returnAfterCancellation(current: Flow) = onClient(current) {
        cancel()
        val mc = Minecraft.getInstance()
        if (mc.screen is DmTakeoverScreen || mc.screen is DmRecoveryScreen) {
            mc.setScreen(current.back ?: TitleScreen())
        }
    }

    private fun run(current: Flow) {
        val client = DmHttpClient(current.participant.config)
        try {
            if (current.parent == null) {
                if (!waitForOffline(current, client)) return
                title = OFFLINE_TITLE
            }
            claimLoop(current, client)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        } catch (error: Throwable) {
            logger.error("DM takeover failed", error)
            finish(current, "接管失败：${error.message ?: "未知错误"}")
        }
    }

    private fun waitForOffline(current: Flow, client: DmHttpClient): Boolean {
        // The disconnect may still be tearing the old level down here; whether the player moved on
        // to another world is checked on the client thread before the takeover screen opens.
        val started = System.currentTimeMillis()
        val deadline = started + OFFLINE_WAIT_MILLIS
        while (isCurrent(current) && System.currentTimeMillis() < deadline) {
            client.getHost(current.participant.hostId).onSuccess { host ->
                when (afterDisconnect(host, System.currentTimeMillis() - started)) {
                    Step.Claim -> return true
                    Step.Abort -> {
                        logger.info("DM host {} is still online; not taking over", current.participant.hostId)
                        finish(current, "房主仍在线，是你和房间的连接中断了。请通过「加入房间」重新进入")
                        return false
                    }
                    else -> {}
                }
            }.onFailure { error -> logger.warn("Cannot query DM host after disconnect", error) }
            Thread.sleep(POLL_MILLIS)
        }
        if (isCurrent(current)) logger.info("DM host {} was not reported offline in time; not taking over", current.participant.hostId)
        finish(current, "没能确认房主是否离线，请稍后通过「加入房间」重新进入")
        return false
    }

    private fun claimLoop(current: Flow, client: DmHttpClient) {
        val participant = current.participant
        val mc = Minecraft.getInstance()
        val cache = DmWorldCache(mc.gameDirectory.toPath(), participant.hostId, participant.config, mc.user.profileId)
        DmDiskCleanup.sweep(cache.dm, cache.config, cache.account)
        fun completed() = runCatching {
            cache.access(replace = true, cancelled = { !isCurrent(current) }) { it.current()?.version() }
        }.getOrElse { logger.warn("Cache progress unavailable", it); null }
        var failures = 0
        while (isCurrent(current)) {
            val claim = client.claimTakeover(participant.hostId, participant.candidateId, completed()).getOrElse { error ->
                failures++
                logger.warn("DM takeover claim failed ({}/{})", failures, MAX_CLAIM_FAILURES, error)
                if (failures >= MAX_CLAIM_FAILURES) {
                    finish(current, "无法接管房间：${error.message ?: "网络错误"}")
                    return
                }
                status = "正在联系服务器…"
                Thread.sleep(NEW_HOST_POLL_MILLIS)
                null
            } ?: continue
            failures = 0
            when (claim) {
                is DmTakeoverClaim.Pending -> {
                    status = "正在确认由谁打开房间…"
                    Thread.sleep(claim.retryAfterMs + 100)
                }
                is DmTakeoverClaim.Claimed -> {
                    status = "其他玩家正在打开房间，稍后会自动进入…"
                    if (!waitForNewHost(current, client)) return
                }
                DmTakeoverClaim.HostOnline -> {
                    reconnect(current)
                    return
                }
                is DmTakeoverClaim.Granted -> {
                    if (!becomeHost(current, client, claim.claimId)) return
                    status = "接管资格已失效，正在重新申请…"
                    if (!waitForNewHost(current, client)) return
                }
                DmTakeoverClaim.Incompatible -> {
                    finish(current, "你的Mod和房间不一致，不能接管房间。${modDifference(client, participant.hostId)}")
                    return
                }
            }
        }
    }

    /** Returns true when this player should claim again because the chosen player gave up. */
    private fun waitForNewHost(current: Flow, client: DmHttpClient): Boolean {
        val deadline = System.currentTimeMillis() + NEW_HOST_WAIT_MILLIS
        while (isCurrent(current) && System.currentTimeMillis() < deadline) {
            Thread.sleep(NEW_HOST_POLL_MILLIS)
            val host = client.getHost(current.participant.hostId)
                .onFailure { error -> logger.warn("Cannot query DM host while waiting for the new host", error) }
                .getOrNull() ?: continue
            when (whileOthersTakeOver(host)) {
                Step.Reconnect -> {
                    reconnect(current)
                    return false
                }
                Step.Claim -> return true
                else -> {}
            }
        }
        finish(current, "等待新房主超时，请稍后从「加入房间」重新进入")
        return false
    }

    /** Returns true when this player lost the claim and should apply again. */
    private fun becomeHost(current: Flow, client: DmHttpClient, claimId: UUID): Boolean {
        val hostId = current.participant.hostId
        val attempt = Attempt(claimId)
        current.attempt = attempt
        if (!isCurrent(current)) {
            release(current, client, claimId)
            return false
        }
        val renewer = executor.submit { renewLoop(current, client, attempt) }
        try {
            status = "正在同步房间存档…"
            val mc = Minecraft.getInstance()
            val cache = DmWorldCache(mc.gameDirectory.toPath(), hostId, current.participant.config, mc.user.profileId)
            val cancelled = { !isCurrent(current) || attempt.claimLost }
            val host = readClaimedHost(cancelled, { Thread.sleep(250) }) { client.getHost(hostId).getOrThrow() }
            if (host.state != "Offline") {
                logger.info("DM host {} reported {} after granting a takeover", hostId, host.state)
                release(current, client, claimId)
                return onClaimLost(current, hostId)
            }
            cache.session.prepareWithPrompt(
                acquire = { prepare ->
                    cache.sync(client, current.participant.candidateId, calebxzau.rdi.mc.client.dm.v3.Mode.Takeover,
                        cancelled) { pool, latest ->
                        val version = latest.version()
                        if (version != host.version()) throw VersionChanged()
                        DmIpc.confirmed(current.ipc, version)
                        prepare(pool, latest)
                    }
                },
                choose = { choice -> chooseRecovery(current, choice, cancelled) },
                notify = { message -> onClient(current) { mc.gui.chat.addMessage(Component.literal(message)) } },
            )
            when (openClaimedWorld(current, attempt, cache.directory)) {
                HostingResult.Failed -> {
                    release(current, client, claimId)
                    finish(current, "无法开始托管房间")
                }
                HostingResult.ClaimRefused -> return isCurrent(current) && onClaimLost(current, hostId)
                else -> Unit
            }
            return false
        } catch (error: Throwable) {
            renewer.cancel(true)
            if (!isCurrent(current) || current.attempt !== attempt) return false
            if (error is RecoveryTimedOut) {
                logger.info("Timed out waiting for a save choice for DM host {}", hostId)
                release(current, client, claimId)
                finish(current, "等了2分钟还没选择存档，已暂停进入。存档没有改动，请重新进入并选择存档。")
                return false
            }
            if (error is DmWorldSession.RecoveryCancelled) {
                logger.info("Cancelled save recovery for DM host {}", hostId)
                returnAfterCancellation(current)
                return false
            }
            if (!attempt.opening && shouldReclaim(error, attempt.claimLost)) {
                release(current, client, claimId)
                return onClaimLost(current, hostId)
            }
            release(current, client, claimId)
            throw error
        } finally {
            renewer.cancel(true)
        }
    }

    /** Both writers open the managed world on the client thread and wait for the real gateway registration. */
    private fun openClaimedWorld(current: Flow, attempt: Attempt, directory: Path): HostingResult? {
        if (!isCurrent(current)) return null
        status = "正在打开世界…"
        onClient(current) {
            if (current.attempt !== attempt) return@onClient
            // A claim lost up to here stops the takeover; a later loss is settled by the gateway.
            attempt.opening = true
            if (attempt.claimLost) {
                attempt.hosting.complete(HostingResult.ClaimRefused)
                return@onClient
            }
            val minecraft = Minecraft.getInstance()
            try {
                WorldOpenFlows(minecraft, LevelStorageSource.createDefault(directory))
                    .openWorld(DmWorldCache.WORLD_NAME) { attempt.hosting.complete(HostingResult.Failed) }
            } catch (error: Exception) {
                logger.error("Cannot open DM world {}", directory, error)
                attempt.hosting.complete(HostingResult.Failed)
            }
        }
        val hosting = try {
            attempt.hosting.get(HOSTING_START_MILLIS, TimeUnit.MILLISECONDS)
        } catch (_: TimeoutException) {
            HostingResult.Failed
        }
        if (!isCurrent(current)) return null
        if (hosting == HostingResult.Ready) {
            logger.info("Took over DM host {}", current.participant.hostId)
            onClient(current) {
                current.attempt = null
                flow = null
            }
        } else if (attempt.opening) {
            leaveWorld(current, attempt)
        }
        return hosting
    }

    // Another participant polling an older master can briefly occupy the checkpoint slot.
    // Keep renewing our claim during this short wait. Never open a world on an uncertain state.
    internal fun readClaimedHost(
        cancelled: () -> Boolean,
        wait: () -> Unit,
        read: () -> DmHostInfo,
    ): DmHostInfo {
        var retries = 0
        while (true) {
            if (cancelled()) throw java.util.concurrent.CancellationException("接管已取消")
            val host = read()
            if (host.state != "Unavailable" || retries++ >= 8) return host
            wait()
        }
    }

    private class VersionChanged : IllegalStateException("房间存档已更新")

    internal fun shouldReclaim(error: Throwable, lost: Boolean): Boolean = when (error) {
        is VersionChanged -> true
        is java.util.concurrent.CancellationException -> lost
        is SyncChunkRequestError -> error.reason in setOf("ClaimLost", "ClaimRequired", "HostOnline")
        is java.io.IOException -> lost && error !is java.nio.file.FileSystemException
        else -> false
    }

    internal class RecoveryTimedOut : TimeoutException()

    private fun chooseRecovery(
        current: Flow, choice: DmWorldSession.Choice, cancelled: () -> Boolean,
    ): DmWorldSession.Decision {
        val answer = CompletableFuture<DmWorldSession.Decision>()
        val mc = Minecraft.getInstance()
        var dialog: DmRecoveryScreen? = null
        var previous: Screen? = null
        onClient(current) {
            if (answer.isDone || cancelled()) return@onClient
            logger.info("Waiting for save choice {} for DM host {}", choice, current.participant.hostId)
            previous = mc.screen
            DmIpc.phase(current.ipc, DmIpc.Phase.RecoveryChoice)
            dialog = DmRecoveryScreen(choice) { answer.complete(it) }
            mc.setScreen(dialog)
        }
        try {
            return awaitRecovery(answer, TimeUnit.SECONDS.toNanos(120), cancelled)
        } finally {
            answer.cancel(false)
            DmIpc.phase(current.ipc, DmIpc.Phase.Recovering, expected = DmIpc.Phase.RecoveryChoice)
            mc.execute { if (dialog != null && mc.screen === dialog) mc.setScreen(previous) }
        }
    }

    internal fun awaitRecovery(
        answer: CompletableFuture<DmWorldSession.Decision>, timeoutNanos: Long, cancelled: () -> Boolean,
    ): DmWorldSession.Decision {
        val deadline = System.nanoTime() + timeoutNanos
        while (!cancelled()) {
            val remaining = deadline - System.nanoTime()
            if (remaining <= 0) throw RecoveryTimedOut()
            try {
                return answer.get(minOf(remaining, TimeUnit.MILLISECONDS.toNanos(100)), TimeUnit.NANOSECONDS)
            } catch (_: TimeoutException) {
                // Poll the lease while waiting for the client thread.
            }
        }
        if (answer.getNow(null) == DmWorldSession.Decision.Cancel) return DmWorldSession.Decision.Cancel
        throw java.util.concurrent.CancellationException("接管已取消")
    }

    private fun onClaimLost(current: Flow, hostId: UUID): Boolean {
        logger.warn("Lost the takeover claim for DM host {}; applying again", hostId)
        current.attempt = null
        return true
    }

    /** Saves and closes a world this player may no longer host, then returns to the takeover screen. */
    private fun leaveWorld(current: Flow, attempt: Attempt) {
        status = "接管资格已失效，正在退出世界…"
        onClient(current) {
            if (current.attempt !== attempt) return@onClient
            val minecraft = Minecraft.getInstance()
            minecraft.level?.let { level ->
                level.disconnect()
                minecraft.disconnect(GenericMessageScreen(Component.translatable("menu.savingLevel")))
            }
            minecraft.setScreen(DmTakeoverScreen(current.parent ?: TitleScreen()))
            attempt.leftWorld.complete(Unit)
        }
        try {
            attempt.leftWorld.get(LEAVE_WORLD_MILLIS, TimeUnit.MILLISECONDS)
        } catch (_: TimeoutException) {
            // Only reachable when the player quit first and dropped the queued task; they chose to leave.
            logger.warn("Timed out leaving the world of DM host {}", current.participant.hostId)
            abandon(current)
        }
    }

    private fun renewLoop(current: Flow, client: DmHttpClient, attempt: Attempt) {
        while (!Thread.currentThread().isInterrupted && !attempt.hosting.isDone) {
            try {
                Thread.sleep(RENEW_INTERVAL_MILLIS)
            } catch (_: InterruptedException) {
                return
            }
            client.renewTakeover(current.participant.hostId, attempt.claimId).onFailure { error ->
                if (error is SyncChunkRequestError && error.reason == "ClaimLost") {
                    if (!attempt.opening) attempt.claimLost = true
                    return
                }
                logger.warn("Failed to renew DM takeover claim", error)
            }
        }
    }

    /** Which mods differ, or an empty string when the room's fingerprint cannot be read. */
    private fun modDifference(client: DmHttpClient, hostId: UUID): String {
        val room = client.getHostMods(hostId).getOrElse { error ->
            logger.warn("Failed to read the mods of DM host {}", hostId, error)
            null
        } ?: return ""
        val local = DmModFingerprints.local(null)
        return DmModFingerprint.describe(DmModFingerprint.diff(room.fingerprint, local), room.fingerprint, local)
    }

    private fun release(current: Flow, client: DmHttpClient, claimId: UUID) {
        current.attempt = null
        client.releaseTakeover(current.participant.hostId, claimId)
            .onFailure { error -> logger.warn("Failed to release DM takeover claim", error) }
    }

    private fun showScreen(current: Flow) {
        onClient(current) {
            val minecraft = Minecraft.getInstance()
            // While the disconnect screen is up the old level may not be cleared yet.
            if (minecraft.screen !is DisconnectedScreen && (minecraft.level != null || minecraft.connection != null)) {
                logger.info("Player entered another world; not taking over DM host {}", current.participant.hostId)
                abandon(current)
                return@onClient
            }
            current.back = minecraft.screen ?: TitleScreen()
            minecraft.setScreen(DmTakeoverScreen(requireNotNull(current.back)))
        }
    }

    private fun reconnect(current: Flow) {
        onClient(current) {
            flow = null
            DmIpc.leave(current.ipc)
            Minecraft.getInstance().setScreen(DmJoinScreen(current.parent ?: TitleScreen(), initialHostId = current.participant.hostId))
        }
    }

    private fun finish(current: Flow, message: String) = onClient(current) {
        status = message
        current.finished = true
        DmIpc.failure(current.ipc, message, terminal = true)
    }

    private fun abandon(current: Flow) = onClient(current) {
        flow = null
        if (!DmHostService.ownsIpcSession(current.ipc)) DmIpc.leave(current.ipc)
    }

    private fun onClient(current: Flow, action: () -> Unit) {
        Minecraft.getInstance().execute { if (isCurrent(current)) action() }
    }
}
