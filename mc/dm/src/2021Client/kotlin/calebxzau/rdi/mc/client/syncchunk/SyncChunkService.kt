package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.dm.DmConfig
import calebxzau.rdi.mc.client.dm.DmSyncUi
import calebxzau.rdi.mc.client.dm.DmHttpClient
import calebxzau.rdi.mc.client.dm.DmIpc
import calebxzau.rdi.mc.client.dm.DmWorldCheckpointService
import calebxzau.rdi.mc.client.syncchunk.DmBuildSuggestions.Signal
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import calebxzau.rdi.mc.syncchunk.SyncChunkList
import net.minecraft.client.server.IntegratedServer
import net.minecraft.core.BlockPos
import net.minecraft.core.registries.BuiltInRegistries
import net.minecraft.network.Connection
import net.minecraft.network.chat.Component
import net.minecraft.server.MinecraftServer
import net.minecraft.server.level.ServerLevel
import net.minecraft.server.level.ServerPlayer
import net.minecraft.tags.BlockTags
import net.minecraft.world.level.ChunkPos
import net.minecraft.world.level.block.BedBlock
import net.minecraft.world.level.block.state.BlockState
import org.slf4j.LoggerFactory
import java.util.Collections
import java.util.UUID
import java.util.WeakHashMap
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

object SyncChunkService {
    const val CONNECTION_PAUSED = "房间连接中断，世界同步已暂停"
    private val logger = LoggerFactory.getLogger(SyncChunkService::class.java)
    private val executor = Executors.newVirtualThreadPerTaskExecutor()
    private val scheduler: ScheduledExecutorService = Executors.newSingleThreadScheduledExecutor { task ->
        Thread(task, "rdi-dm-sync-chunk-retry").apply { isDaemon = true }
    }
    private val lifecycle = AtomicLong()
    private var binding: Binding? = null

    private data class Binding(
        val epoch: Long,
        val scopeId: Long,
        val hostId: UUID,
        val sessionId: UUID,
        val accountId: UUID,
        val owner: IntegratedServer,
        val controller: DmSyncChunkSessionController,
        val suggestions: DmBuildSuggestions,
        val welcomed: MutableSet<Connection>,
    )

    internal fun begin(hostId: UUID, sessionId: UUID, integratedServer: IntegratedServer, ipc: DmBridge.Session) {
        val epoch = lifecycle.incrementAndGet()
        integratedServer.execute {
            if (lifecycle.get() != epoch) return@execute
            val previous = binding
            val retained = previous?.takeIf { it.owner === integratedServer && it.hostId == hostId }
            val snapshot = retained?.controller?.currentSnapshot()
            previous?.controller?.stop()
            binding = null
            val transport = if (DmIpc.launcherWriter) {
                LauncherSyncChunkTransport { method, hostId, arguments ->
                    DmIpc.operation(ipc, method, hostId, arguments)
                }
            } else {
                val config = DmConfig.fromSystemProperty().getOrElse { error ->
                    notifyAll(integratedServer, "无法加载标记列表：${error.message ?: "配置无效"}")
                    sendPayload(integratedServer, emptyList())
                    return@execute
                } ?: run {
                    notifyAll(integratedServer, "未配置房间服务，无法加载标记列表")
                    sendPayload(integratedServer, emptyList())
                    return@execute
                }
                object : DmSyncChunkSessionController.Transport {
                    private val client = DmHttpClient(config)
                    override fun get(hostId: UUID, sessionId: UUID) = client.getSyncChunks(hostId, sessionId)
                    override fun add(hostId: UUID, sessionId: UUID, revision: Long, playerId: UUID, chunk: SyncChunkKey) =
                        client.addSyncChunk(hostId, sessionId, revision, playerId, chunk)
                    override fun remove(hostId: UUID, sessionId: UUID, revision: Long, playerId: UUID, chunk: SyncChunkKey, asOwner: Boolean) =
                        if (asOwner) client.removeSyncChunkAsOwner(hostId, revision, chunk)
                        else client.removeSyncChunk(hostId, sessionId, revision, playerId, chunk)
                }
            }
            val controller = DmSyncChunkSessionController(
                transport = transport,
                background = executor,
                retryLater = { task -> scheduler.schedule(task, 2, TimeUnit.SECONDS) },
                dispatch = { task -> integratedServer.execute(task) },
                listener = listenerFor(integratedServer, epoch),
                initialSnapshot = snapshot,
                accountId = ipc.identity.accountId,
            )
            binding = Binding(epoch, epoch, hostId, sessionId, ipc.identity.accountId, integratedServer, controller,
                retained?.suggestions ?: DmBuildSuggestions(), retained?.welcomed ?: Collections.newSetFromMap(WeakHashMap()))
            controller.begin(hostId, sessionId)
        }
    }

    fun pause(owner: IntegratedServer, message: String = "区块标记暂时不可用") {
        val epoch = lifecycle.incrementAndGet()
        owner.execute {
            if (lifecycle.get() != epoch) return@execute
            val current = binding ?: return@execute
            if (current.owner !== owner) return@execute
            binding = current.copy(epoch = epoch)
            current.controller.pause(message)
        }
    }

    fun stop(owner: IntegratedServer) {
        val epoch = lifecycle.incrementAndGet()
        owner.execute {
            if (lifecycle.get() != epoch) return@execute
            val current = binding ?: return@execute
            if (current.owner !== owner) return@execute
            current.controller.stop()
            binding = null
            sendPayload(owner, emptyList())
        }
    }

    fun isDmHost(player: ServerPlayer): Boolean = binding?.owner === player.server
    fun isReady(player: ServerPlayer): Boolean = binding?.let {
        it.owner === player.server && it.epoch == lifecycle.get() && it.controller.canEdit()
    } == true

    fun onJoin(player: ServerPlayer) {
        val current = binding?.takeIf { it.owner === player.server } ?: return
        if (current.controller.currentSnapshot() != null) sendSyncChunksTo(player)
        welcomeWhenReady(player)
    }

    // The host and early guests can be present before the first list arrives.
    private fun welcomeWhenReady(player: ServerPlayer) {
        if (isReady(player) && binding?.welcomed?.add(player.connection.connection) == true) {
            player.sendSystemMessage(DmSyncUi.welcome())
        }
    }

    internal fun suggestionCount(player: ServerPlayer): Int? =
        if (isReady(player)) binding?.suggestions?.unmarkedCount(all(player.server).toHashSet()) else null

    internal fun suggestions(player: ServerPlayer): List<DmBuildSuggestions.Suggestion>? {
        if (!isReady(player)) return null
        val current = binding ?: return null
        val snapshot = current.controller.currentSnapshot() ?: return null
        return current.suggestions.unmarked(snapshot.chunks.mapTo(HashSet()) { it.key })
    }

    internal fun recordPlacement(player: ServerPlayer, pos: BlockPos, previous: BlockState, placed: BlockState) {
        if (placed.isAir || placed.block == previous.block) return
        val current = binding?.takeIf { it.owner === player.server } ?: return
        val key = target(player.serverLevel(), pos)
        if (!current.suggestions.placed(key, pos.asLong(), placementSignal(placed))) return
        if (!isReady(player) || current.controller.currentSnapshot()?.chunks?.any { it.key == key } != false) return
        if (current.suggestions.firstHintFor(player.uuid)) {
            player.sendSystemMessage(DmSyncUi.constructionHint(key == target(player.serverLevel(), player.blockPosition())))
        }
    }

    private fun placementSignal(state: BlockState): Signal? {
        if (state.block is BedBlock) return Signal.Bed
        val suffix = BuiltInRegistries.BLOCK.getKey(state.block).path.substringAfterLast('_')
        if (state.`is`(BlockTags.RAILS) || suffix == "pipe" || suffix == "cable" || suffix == "shaft") return Signal.Transport
        return if (state.hasBlockEntity()) Signal.BlockEntity else null
    }

    fun add(player: ServerPlayer): Boolean = request(player, DmSyncChunkOperationKind.Add, target(player.serverLevel(), player.blockPosition()))
    fun remove(player: ServerPlayer): Boolean = request(player, DmSyncChunkOperationKind.Remove, target(player.serverLevel(), player.blockPosition()))

    fun hasSyncChunk(level: ServerLevel, chunkPos: ChunkPos): Boolean = binding?.takeIf { it.owner === level.server }?.controller?.currentSnapshot()?.chunks?.any {
        it.key.dimensionId == level.dimension().location().toString() && it.key.chunkX == chunkPos.x && it.key.chunkZ == chunkPos.z
    } == true

    fun all(server: MinecraftServer): List<SyncChunkKey> = binding?.takeIf { it.owner === server }?.controller?.currentSnapshot()?.chunks?.map { it.key } ?: emptyList()

    fun entries(server: MinecraftServer): List<DmSyncChunkEntry> = binding?.takeIf { it.owner === server }?.controller?.currentSnapshot()?.chunks ?: emptyList()
    fun limits(server: MinecraftServer): DmSyncChunkLimits? = binding?.takeIf { it.owner === server }?.controller?.currentSnapshot()?.limits

    fun snapshotForBackup(owner: IntegratedServer): Result<List<SyncChunkKey>> = backupSnapshot(owner).map { it.chunks }

    data class BackupSnapshot(val revision: Long, val chunks: List<SyncChunkKey>)

    internal fun refreshSince(owner: IntegratedServer, since: Long): Boolean {
        val current = binding ?: return false
        if (current.owner !== owner || current.epoch != lifecycle.get()) return false
        return current.controller.refreshSince(since)
    }

    internal fun refreshForFinal(owner: IntegratedServer, timeoutMillis: Long): Result<Unit> {
        val current = binding
        if (current == null || current.owner !== owner || current.epoch != lifecycle.get()) {
            return Result.failure(IllegalStateException("房间连接已变化"))
        }
        return current.controller.refreshForFinal(timeoutMillis)
    }

    fun backupSnapshot(owner: IntegratedServer, expectedHostId: UUID? = null, expectedSessionId: UUID? = null): Result<BackupSnapshot> = runCatching {
        val current = binding ?: error("标记列表尚未加载")
        check(current.owner === owner) { "当前世界不是DM房主世界" }
        expectedHostId?.let { check(current.hostId == it) { "房间已变化" } }
        expectedSessionId?.let { check(current.sessionId == it) { "房间连接已变化" } }
        check(current.epoch == lifecycle.get()) { "房间连接已变化" }
        check(current.controller.canEdit()) { "DM标记列表暂时不可用" }
        if (DmIpc.launcherWriter) check(current.controller.canCapture()) { "区块标记正在确认，请稍后同步" }
        val snapshot = current.controller.currentSnapshot() ?: error("标记列表尚未加载")
        BackupSnapshot(snapshot.revision, snapshot.chunks.map { it.key })
    }

    private fun sendSyncChunksTo(player: ServerPlayer) {
        if (player.server !is IntegratedServer) return
        chunkList(entries(player.server))?.let { DmSyncChunkNetwork.sendList(player, it) }
    }

    private fun request(player: ServerPlayer, kind: DmSyncChunkOperationKind, key: SyncChunkKey): Boolean {
        val server = player.server as? IntegratedServer ?: return false
        val current = binding
        if (current?.owner !== server || current.epoch != lifecycle.get() || !current.controller.canEdit()) return false
        if (player.uuid == current.accountId && !player.connection.connection.isMemoryConnection) return false
        return current.controller.request(DmSyncChunkOperation(kind, player.uuid, key))
    }

    private fun listenerFor(server: IntegratedServer, scopeId: Long) = object : DmSyncChunkSessionController.Listener {
        private fun active() = lifecycle.get() == binding?.epoch && binding?.owner === server && scopeId == binding?.scopeId

        override fun onSnapshot(snapshot: DmSyncChunkSnapshot, loading: Boolean) {
            if (!active()) return
            DmWorldCheckpointService.refreshProtection(server)
            sendPayload(server, snapshot.chunks)
            if (!loading) server.playerList.players.forEach(::welcomeWhenReady)
        }

        override fun onOperationAccepted(operation: DmSyncChunkOperation, mutation: DmSyncChunkMutation) {
            if (!active()) return
            val player = server.playerList.getPlayer(operation.playerId) ?: return
            val underfoot = operation.chunk == target(player.serverLevel(), player.blockPosition())
            player.sendSystemMessage(DmSyncUi.confirmation(mutation, underfoot))
        }

        override fun onOperationFailed(operation: DmSyncChunkOperation, message: String) {
            if (active()) server.playerList.getPlayer(operation.playerId)?.sendSystemMessage(Component.literal(message))
        }

        override fun onOperationReconciled(operation: DmSyncChunkOperation, achieved: Boolean) {
            if (active()) server.playerList.getPlayer(operation.playerId)?.sendSystemMessage(Component.literal(if (achieved) "区块标记已更新" else "标记未生效，请重试"))
        }

        override fun onUnavailable(message: String) {
            if (!active()) return
            DmWorldCheckpointService.refreshProtection(server)
            // The host already saw the reconnect notice. Guests still need to know why marking stopped.
            if (message == CONNECTION_PAUSED) {
                server.playerList.players.filterNot { it.connection.connection.isMemoryConnection }
                    .forEach { it.sendSystemMessage(Component.literal(message)) }
            } else {
                notifyAll(server, message)
            }
        }
    }

    private fun target(level: ServerLevel, pos: BlockPos): SyncChunkKey {
        val chunk = ChunkPos(pos)
        return SyncChunkKey(level.dimension().location().toString(), chunk.x, chunk.z)
    }

    /** Null when the DM list breaks the shared list rules; the failure is logged and nothing is sent. */
    private fun chunkList(entries: List<DmSyncChunkEntry>): SyncChunkList? =
        runCatching { SyncChunkList(entries.map { it.key }) }.getOrElse { exception ->
            logger.error("Failed to prepare the DM sync chunk list", exception)
            null
        }

    private fun sendPayload(server: MinecraftServer, entries: List<DmSyncChunkEntry>) {
        if (server !is IntegratedServer) return
        val list = chunkList(entries) ?: return
        server.playerList.players.forEach { DmSyncChunkNetwork.sendList(it, list) }
    }

    private fun notifyAll(server: MinecraftServer, message: String) = server.playerList.players.forEach { it.sendSystemMessage(Component.literal(message)) }
}
