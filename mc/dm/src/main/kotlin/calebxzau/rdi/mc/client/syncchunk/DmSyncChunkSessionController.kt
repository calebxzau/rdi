package calebxzau.rdi.mc.client.syncchunk
import calebxzau.rdi.mc.syncchunk.SyncChunkKey

import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor
import java.util.concurrent.TimeUnit

/** Master-authoritative DM sync-chunk state machine. Calls are owned by the integrated-server dispatcher. */
class DmSyncChunkSessionController(
    private val transport: Transport,
    private val background: Executor,
    private val retryLater: (Runnable) -> Unit,
    private val dispatch: (Runnable) -> Unit,
    private val listener: Listener,
    initialSnapshot: DmSyncChunkSnapshot? = null,
    private val accountId: UUID? = null,
) {
    interface Transport {
        fun get(hostId: UUID, sessionId: UUID): Result<DmSyncChunkSnapshot>
        fun add(hostId: UUID, sessionId: UUID, revision: Long, playerId: UUID, chunk: SyncChunkKey): Result<DmSyncChunkMutation>
        fun remove(hostId: UUID, sessionId: UUID, revision: Long, playerId: UUID, chunk: SyncChunkKey, asOwner: Boolean = false): Result<DmSyncChunkMutation>
    }

    interface Listener {
        fun onSnapshot(snapshot: DmSyncChunkSnapshot, loading: Boolean)
        fun onOperationAccepted(operation: DmSyncChunkOperation, mutation: DmSyncChunkMutation)
        fun onOperationFailed(operation: DmSyncChunkOperation, message: String)
        fun onOperationReconciled(operation: DmSyncChunkOperation, achieved: Boolean)
        fun onUnavailable(message: String)
    }

    private var token = 0L
    private var hostId: UUID? = null
    private var sessionId: UUID? = null
    private var snapshot: DmSyncChunkSnapshot? = initialSnapshot
    private var loading = false
    private var refreshing = false
    private var loadedAt = Long.MIN_VALUE
    private var paused = false
    private var inFlight: Pending? = null
    private var mutationDone = CompletableFuture<Result<DmSyncChunkMutation>>()
    private var recovering: Pending? = null
    private var lastUnavailableMessage: String? = null
    private val queue = ArrayDeque<DmSyncChunkOperation>()

    fun begin(host: UUID, session: UUID) {
        cancelQueued("房间连接已切换，操作未提交")
        inFlight?.let { listener.onOperationFailed(it.operation, "房间连接已切换，操作结果未知") }
        inFlight = null
        recovering = null
        hostId = host
        sessionId = session
        token++
        paused = false
        lastUnavailableMessage = null
        loadedAt = Long.MIN_VALUE
        refreshing = false
        loading = true
        listener.onSnapshot(snapshot ?: EMPTY, true)
        load(token)
    }

    fun pause(message: String = "区块标记暂时不可用") {
        token++
        cancelQueued(message)
        inFlight?.let { listener.onOperationFailed(it.operation, "操作结果未知：$message") }
        inFlight = null
        recovering = null
        loading = false
        refreshing = false
        paused = true
        notifyUnavailable(message)
    }

    fun stop() {
        token++
        cancelQueued("房间已关闭")
        inFlight?.let { listener.onOperationFailed(it.operation, "房间已关闭，操作结果未知") }
        inFlight = null
        recovering = null
        hostId = null
        sessionId = null
        snapshot = null
        loading = false
        refreshing = false
        paused = true
        lastUnavailableMessage = null
        listener.onSnapshot(EMPTY, false)
    }

    fun currentSnapshot(): DmSyncChunkSnapshot? = snapshot
    fun canEdit(): Boolean = !loading && !paused && snapshot != null
    internal fun canCapture(): Boolean = canEdit() && !refreshing && inFlight == null

    /** A creator can edit the list outside this session. Serialize reads with local edits. */
    internal fun refreshSince(since: Long): Boolean {
        if (!canCapture()) return false
        if (loadedAt >= since) return true
        refreshing = true
        load(token)
        return false
    }

    /** Shutdown runs on the server thread after its tick loop, so callbacks can no longer run. */
    internal fun refreshForFinal(timeoutMillis: Long): Result<Unit> = runCatching {
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMillis)
        check(!paused && snapshot != null) { "标记列表不可用" }
        val host = checkNotNull(hostId)
        val session = checkNotNull(sessionId)
        token++
        refreshing = false
        cancelQueued("房间正在关闭，尚未提交的标记已取消")
        val pending = inFlight
        val result = pending?.let { mutationDone.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS) }
        val read = CompletableFuture.supplyAsync({ transport.get(host, session).getOrThrow() }, background)
        val next = read.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
        checkRevision(next)
        if (pending != null && result != null) {
            result.onSuccess {
                check(it.snapshot.revision == pending.revision + 1 && next.revision >= it.snapshot.revision &&
                    (next.revision != it.snapshot.revision || next.chunks == it.snapshot.chunks)) { "标记列表版本异常" }
            }.onFailure { error ->
                val rejected = (error as? SyncChunkRequestError)?.reason in
                    setOf("RevisionConflict", "OwnedByOther", "TotalLimitReached", "InvalidRequest")
                check(rejected || next.revision > pending.revision) { "标记结果尚未确认" }
            }
            listener.onOperationReconciled(pending.operation, achieved(pending.operation, next))
        }
        inFlight = null
        recovering = null
        loading = false
        snapshot = next
    }

    private fun checkRevision(next: DmSyncChunkSnapshot) {
        val previous = snapshot ?: return
        check(next.revision > previous.revision ||
            (next.revision == previous.revision && next.chunks == previous.chunks)) { "标记列表版本异常" }
    }

    fun request(operation: DmSyncChunkOperation): Boolean {
        if (!canEdit()) {
            listener.onOperationFailed(operation, "标记列表仍在加载中或暂时不可用")
            return false
        }
        val occupied = queue.size + if (inFlight == null) 0 else 1
        if (occupied >= MAX_QUEUE) {
            listener.onOperationFailed(operation, "标记操作过多，请稍后再试")
            return false
        }
        queue.addLast(operation)
        pump()
        return true
    }

    private fun load(expectedToken: Long) {
        val host = hostId ?: return
        val session = sessionId ?: return
        val started = System.nanoTime()
        background.execute {
            val result = transport.get(host, session)
            dispatch(Runnable { onLoad(expectedToken, started, result) })
        }
    }

    private fun onLoad(expectedToken: Long, started: Long, result: Result<DmSyncChunkSnapshot>) {
        if (expectedToken != token) return
        val wasRefreshing = refreshing
        refreshing = false
        result.onSuccess {
            if (runCatching { checkRevision(it) }.isFailure) {
                loading = false
                paused = true
                cancelQueued("标记列表版本异常，操作已取消")
                notifyUnavailable("标记列表版本异常，区块标记暂时不可用")
                return@onSuccess
            }
            loadedAt = started
            val pending = recovering
            if (pending == null) {
                val changed = snapshot?.revision != it.revision || snapshot?.limits != it.limits
                snapshot = it
                loading = false
                paused = false
                lastUnavailableMessage = null
                if (changed) cancelQueued("标记列表有更新，操作已取消")
                if (!wasRefreshing || changed) listener.onSnapshot(it, false)
                pump()
            } else when {
                it.revision > pending.revision -> {
                    snapshot = it
                    loading = false
                    paused = false
                    lastUnavailableMessage = null
                    recovering = null
                    inFlight = null
                    listener.onSnapshot(it, false)
                    listener.onOperationReconciled(pending.operation, achieved(pending.operation, it))
                    pump()
                }
                it.revision == pending.revision -> {
                    snapshot = it
                    listener.onSnapshot(it, true)
                    retryFrozen(pending)
                }
                else -> {
                    loading = false
                    paused = true
                    notifyUnavailable("标记列表版本回退，暂时无法确认操作")
                }
            }
        }.onFailure { error ->
            if ((error as? SyncChunkRequestError)?.reason == "HostNotFound") {
                loading = false
                paused = true
                notifyUnavailable("找不到房间，区块标记暂时不可用")
                return@onFailure
            }
            loading = true
            notifyUnavailable(error.message ?: "无法加载标记列表")
            retryLater(Runnable { dispatch(Runnable { if (expectedToken == token) load(expectedToken) }) })
        }
    }

    private fun pump() {
        if (loading || refreshing || paused || inFlight != null) return
        val operation = queue.removeFirstOrNull() ?: return
        val host = hostId
        val session = sessionId
        val revision = snapshot?.revision
        if (host == null || session == null || revision == null) {
            listener.onOperationFailed(operation, "标记列表尚未加载")
            return
        }
        val asOwner = operation.kind == DmSyncChunkOperationKind.Remove && operation.playerId == accountId &&
            snapshot?.chunks?.any { it.key == operation.chunk && it.ownerId != operation.playerId } == true
        submit(host, session, Pending(operation, revision, asOwner))
    }

    private fun retryFrozen(pending: Pending) {
        val host = hostId ?: return
        val session = sessionId ?: return
        submit(host, session, pending)
    }

    private fun submit(host: UUID, session: UUID, pending: Pending) {
        inFlight = pending
        val requestToken = token
        val operation = pending.operation
        val done = CompletableFuture<Result<DmSyncChunkMutation>>()
        mutationDone = done
        background.execute {
            val result = when (operation.kind) {
                DmSyncChunkOperationKind.Add -> transport.add(host, session, pending.revision, operation.playerId, operation.chunk)
                DmSyncChunkOperationKind.Remove -> transport.remove(host, session, pending.revision, operation.playerId, operation.chunk, pending.asOwner)
            }
            done.complete(result)
            dispatch(Runnable { onMutation(requestToken, pending, result) })
        }
    }

    private fun onMutation(expectedToken: Long, pending: Pending, result: Result<DmSyncChunkMutation>) {
        if (expectedToken != token || inFlight != pending) return
        result.onSuccess { mutation ->
            if (mutation.snapshot.revision != pending.revision + 1) {
                beginRecovery(pending, "标记列表版本异常，正在重新确认")
                return@onSuccess
            }
            inFlight = null
            recovering = null
            loading = false
            paused = false
            snapshot = mutation.snapshot
            listener.onSnapshot(mutation.snapshot, false)
            listener.onOperationAccepted(pending.operation, mutation)
            pump()
        }.onFailure { error ->
            when ((error as? SyncChunkRequestError)?.reason) {
                "RevisionConflict" -> {
                    if (recovering == pending) {
                        loading = true
                        load(token)
                    } else {
                        inFlight = null
                        cancelQueued("标记列表有更新，操作已取消")
                        loading = true
                        listener.onOperationFailed(pending.operation, "标记列表有更新，操作未执行")
                        load(token)
                    }
                }
                "OwnedByOther", "TotalLimitReached", "InvalidRequest" -> {
                    inFlight = null
                    recovering = null
                    val message = when (error.reason) {
                        "OwnedByOther" -> "这里已由其他玩家标记，标记者和房间创建者可以取消"
                        "TotalLimitReached" -> "已达到房间的区块标记上限，请先取消不需要的标记"
                        else -> "无法修改这里的标记，请换个位置重试"
                    }
                    listener.onOperationFailed(pending.operation, message)
                    pump()
                }
                "SessionUnavailable", "HostNotFound" -> {
                    inFlight = null
                    recovering = null
                    cancelQueued("房间连接已失效，操作未提交")
                    loading = false
                    paused = true
                    listener.onOperationFailed(pending.operation, "房间连接已失效，请重新加入后检查标记")
                    notifyUnavailable("房间连接已失效，区块标记暂时不可用")
                }
                else -> beginRecovery(pending, "标记结果未知，正在重新确认")
            }
        }
    }

    private fun beginRecovery(pending: Pending, message: String) {
        recovering = pending
        cancelQueued("操作已暂停，正在确认标记状态")
        loading = true
        notifyUnavailable(message)
        load(token)
    }

    private fun achieved(operation: DmSyncChunkOperation, current: DmSyncChunkSnapshot): Boolean {
        val entry = current.chunks.firstOrNull { it.key == operation.chunk }
        return when (operation.kind) {
            DmSyncChunkOperationKind.Add -> entry?.ownerId == operation.playerId
            DmSyncChunkOperationKind.Remove -> entry == null
        }
    }

    private fun cancelQueued(message: String) {
        queue.forEach { listener.onOperationFailed(it, message) }
        queue.clear()
    }

    private fun notifyUnavailable(message: String) {
        if (lastUnavailableMessage == message) return
        lastUnavailableMessage = message
        listener.onUnavailable(message)
    }

    private data class Pending(val operation: DmSyncChunkOperation, val revision: Long, val asOwner: Boolean)

    companion object {
        private const val MAX_QUEUE = 64
        private val EMPTY = DmSyncChunkSnapshot(0, emptyList(), DmSyncChunkLimits(256))
    }
}
