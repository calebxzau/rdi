package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import java.io.FilterInputStream
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.nio.file.Files
import java.nio.file.Path
import java.time.Duration
import java.util.UUID
import java.util.concurrent.CancellationException
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkEntry
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkLimits
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkMutation
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkSnapshot
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import calebxzau.rdi.mc.client.syncchunk.SyncChunkRequestError

class DmHttpStatusException(val status: Int) : IllegalArgumentException("DM服务器返回HTTP$status")

data class DmHostInfo(
    val id: UUID,
    val name: String,
    val state: String? = null,
    val gamePort: Int? = null,
    val checkpointCycleId: UUID? = null,
    /** "Electing" or "Claimed" while a takeover is in progress. */
    val takeover: String? = null,
    /** Overall hash of the room's static registries; null until the room records its mods. */
    val modFingerprint: String? = null,
    val creatorId: UUID? = null,
    val lastHostId: UUID? = null,
    val modpackId: UUID? = null,
    val packVer: String? = null,
    val checkpointSequence: Long = 0,
    val checkpointManifestSha1: String? = null,
    val modpackSource: String = "v1",
    val modpackVersionId: UUID? = null,
    val modpackRevId: Int? = null,
)
data class DmCandidateMetrics(
    val startupMs: Long?,
    val maxMemoryBytes: Long,
    val cpuCores: Int,
    val rttMs: Int?,
    val downloadBps: Long?,
    val uploadBps: Long?,
    val registryFingerprint: String? = null,
)
sealed interface DmTakeoverClaim {
    data class Granted(val claimId: UUID, val leaseMs: Long) : DmTakeoverClaim
    data class Pending(val retryAfterMs: Long) : DmTakeoverClaim
    data class Claimed(val retryAfterMs: Long) : DmTakeoverClaim
    data object HostOnline : DmTakeoverClaim
    /** This player's mods differ from the room's. */
    data object Incompatible : DmTakeoverClaim
}
data class DmGatewayInfo(
    val publicHost: String?,
    val tunnelPort: Int,
    val worldCheckpointApiVersion: Int? = null,
    val serverTimeSeconds: Long? = null,
)
data class DmWorldSnapshotLimits(
    val maxUploadBytes: Long,
    val maxExpandedBytes: Long,
    val maxFileBytes: Long,
    val maxNbtBytes: Long,
    val maxMetadataBytes: Long,
    val maxWorldEntries: Int,
    val maxPathBytes: Int,
    val maxPathDepth: Int,
)

internal fun validateWorldSnapshotLimits(limits: DmWorldSnapshotLimits) {
    require(limits.maxUploadBytes > 0L)
    require(limits.maxExpandedBytes > 0L)
    require(limits.maxFileBytes > 0L)
    require(limits.maxNbtBytes > 0L)
    require(limits.maxMetadataBytes > 0L)
    require(limits.maxWorldEntries > 0)
    require(limits.maxPathBytes > 0)
    require(limits.maxPathDepth > 0)
}

class DmHttpClient(
    private val config: DmConfig,
    private val tickets: DmTicketSource = DmTickets,
    private val cancelled: () -> Boolean = { false },
) {
    init {
        DmIpc.network.validateTransport(config)
    }

    private fun checkActive() {
        if (cancelled() || Thread.currentThread().isInterrupted) throw CancellationException("DM请求已取消")
    }

    fun info(): Result<DmGatewayInfo> = getJson(request("info").timeout(Duration.ofSeconds(5))).mapCatching { json ->
        DmGatewayInfo(
            json.stringOrNull("publicHost"),
            json.get("tunnelPort").asInt,
            json.get("worldCheckpointApiVersion")?.takeUnless { it.isJsonNull }?.asInt,
            json.get("serverTimeSeconds")?.takeUnless { it.isJsonNull }?.asLong,
        )
    }

    fun getHost(id: UUID): Result<DmHostInfo> = runCatching {
        val host = hostInfo(getJson(playerRequest("hosts/$id")).getOrThrow())
        require(host.id == id) { "房间编号不符" }
        if (DmIpc.network == DmNetwork.Service || host.modpackSource != "v1" ||
            host.modpackVersionId != null || host.modpackRevId != null
        ) {
            DmPackContext.fromSystemProperty().getOrThrow().validateHost(host)
        }
        host
    }

    /** The room's full mod fingerprint, or null for a room that has not recorded one. */
    fun getHostMods(id: UUID): Result<DmRoomMods?> = runCatching { playerRequest("hosts/$id/mods") }.mapCatching { getJson(it).getOrThrow() }.mapCatching { data ->
        data.getAsJsonObject("fingerprint")?.let { fingerprint ->
            DmRoomMods(DmModFingerprint.fromJson(fingerprint), data.stringOrNull("updatedBy")?.let(UUID::fromString))
        }
    }

    internal fun createWorld(archive: Path, cancelled: () -> Boolean = { false }, onProgress: (Long, Long) -> Unit): Result<Pair<UUID, Version>> = runCatching {
        val size = Files.size(archive)
        fun send(): JsonObject = sendUploadJson(playerRequest("hosts").timeout(Duration.ofMinutes(10))
            .header("Content-Type", "application/octet-stream")
            .POST(HttpRequest.BodyPublishers.ofInputStream {
                ProgressInputStream(Files.newInputStream(archive)) { onProgress(it, size) }
            }))
        val result = DmTransferRetry.run(cancelled) { send() }
        UUID.fromString(result.get("id").asString) to result.getAsJsonObject("version").asVersion()
    }

    internal fun worldUpload(id: UUID, session: UUID, archive: Path, sha: String) = runCatching {
        sendUploadJson(request("hosts/$id/world-checkpoint/upload")
            .timeout(Duration.ofSeconds(DmWorldSyncTiming.UPLOAD_TIMEOUT_SECONDS))
            .header("Content-Type", "application/octet-stream")
            .header("X-DM-Session", session.toString())
            .header("X-DM-Upload-Sha1", sha)
            .POST(HttpRequest.BodyPublishers.ofFile(archive))).asVersion()
    }

    internal fun worldStatus(id: UUID, session: UUID): Result<Pair<Version, String?>> = runCatching {
        val data = checkpointJson("hosts/$id/world-checkpoint/status", session)
        data.getAsJsonObject("version").asVersion() to data.stringOrNull("uploadSha1")
    }

    internal fun transfer(id: UUID, route: String, bytes: ByteArray, cancelled: () -> Boolean = { false }, receive: (java.io.DataInputStream) -> Unit): Long? {
        fun stopped() = cancelled() || this.cancelled() || Thread.currentThread().isInterrupted
        if (stopped()) throw CancellationException("存档下载已取消")
        val started = System.nanoTime()
        val request = playerRequest("hosts/$id/world-checkpoint/$route")
            .timeout(Duration.ofSeconds(30))
            .header("Content-Type", "application/octet-stream")
            .POST(HttpRequest.BodyPublishers.ofByteArray(bytes)).build()
        val response = DmTransferRetry.send {
            if (stopped()) throw CancellationException("存档下载已取消")
            sendRequest(request, HttpResponse.BodyHandlers.ofInputStream())
        }
        var total = 0L
        DmDownloadStream(response.body(), ::stopped).use { input ->
            if (stopped()) throw CancellationException("存档下载已取消")
            if (response.statusCode() != 200) {
                parseCheckpointResponse(input.readNBytes(8192).decodeToString(), response.statusCode())
                error("存档服务器响应无效")
            }
            receive(java.io.DataInputStream(ProgressInputStream(input) { total = it }.buffered(65536)))
        }
        if (stopped()) throw CancellationException("存档下载已取消")
        return if (total >= 32768L) bytesPerSecond(total, System.nanoTime() - started) else null
    }

    fun canJoinSession(hostId: UUID, sessionId: UUID, playerId: UUID): Result<Boolean> = runCatching {
        val query = request("hosts/$hostId/session/members/$playerId")
            .timeout(Duration.ofSeconds(5))
            .header("X-DM-Session", sessionId.toString()).GET().build()
        val response = sendRequest(query, HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))
        checkAuthenticated(response.statusCode())
        val envelope = JsonParser.parseString(response.body()).asJsonObject
        require(response.statusCode() == 200 && envelope.get("code")?.asInt == 0) {
            envelope.stringOrNull("msg") ?: "进房权限核验失败"
        }
        val canJoin = envelope.getAsJsonPrimitive("data")
        require(canJoin != null && canJoin.isBoolean) { "进房权限核验响应无效" }
        canJoin.asBoolean
    }

    fun reportCandidate(hostId: UUID, candidateId: UUID, metrics: DmCandidateMetrics): Result<Unit> = runCatching {
        val body = JsonObject().apply {
            metrics.startupMs?.let { addProperty("startupMs", it) }
            addProperty("maxMemoryBytes", metrics.maxMemoryBytes)
            addProperty("cpuCores", metrics.cpuCores)
            metrics.rttMs?.let { addProperty("rttMs", it) }
            metrics.downloadBps?.let { addProperty("downloadBps", it) }
            metrics.uploadBps?.let { addProperty("uploadBps", it) }
            metrics.registryFingerprint?.let { addProperty("registryFingerprint", it) }
        }
        sendCheckpointJson(playerRequest("hosts/$hostId/candidates/$candidateId").timeout(Duration.ofSeconds(10))
            .header("Content-Type", "application/json")
            .PUT(HttpRequest.BodyPublishers.ofString(body.toString())))
    }

    /** Errors other than "the host is still online" arrive as [SyncChunkRequestError] with the master's reason. */
    internal fun claimTakeover(hostId: UUID, candidateId: UUID, completed: Version? = null): Result<DmTakeoverClaim> = runCatching {
        val body = JsonObject().apply {
            addProperty("candidateId", candidateId.toString())
            completed?.let { add("completed", it.json()) }
        }
        val data = try {
            sendCheckpointJson(playerRequest("hosts/$hostId/takeover").timeout(Duration.ofSeconds(10))
                .header("Content-Type", "application/json")
                .POST(HttpRequest.BodyPublishers.ofString(body.toString())))
        } catch (error: SyncChunkRequestError) {
            if (error.reason == "HostOnline") return@runCatching DmTakeoverClaim.HostOnline
            throw error
        }
        when (val outcome = data.get("outcome")?.asString) {
            "Granted" -> DmTakeoverClaim.Granted(UUID.fromString(data.get("claimId").asString), data.get("leaseMs").asLong)
            "Pending" -> DmTakeoverClaim.Pending(data.get("retryAfterMs").asLong)
            "Claimed" -> DmTakeoverClaim.Claimed(data.get("retryAfterMs").asLong)
            "Incompatible" -> DmTakeoverClaim.Incompatible
            else -> error("未知接管结果：$outcome")
        }
    }

    fun renewTakeover(hostId: UUID, claimId: UUID): Result<Unit> = runCatching {
        sendCheckpointJson(playerRequest("hosts/$hostId/takeover/$claimId").timeout(Duration.ofSeconds(10))
            .PUT(HttpRequest.BodyPublishers.noBody()))
    }

    fun releaseTakeover(hostId: UUID, claimId: UUID): Result<Unit> = runCatching {
        sendCheckpointJson(playerRequest("hosts/$hostId/takeover/$claimId").timeout(Duration.ofSeconds(10)).DELETE())
    }

    /** Tells the master this host is shutting down, so its guests wait for the final checkpoint. */
    fun announceLeaving(hostId: UUID, sessionId: UUID): Result<Unit> = runCatching {
        val response = sendRequest(
            request("hosts/$hostId/leaving").header("X-DM-Session", sessionId.toString())
                .timeout(Duration.ofSeconds(3)).POST(HttpRequest.BodyPublishers.noBody()).build(),
            HttpResponse.BodyHandlers.ofString(Charsets.UTF_8),
        )
        parseResponse(response.body(), response.statusCode())
    }

    /** Best of three round trips to the selected DM master endpoint. */
    fun measureRttMillis(): Result<Int> = runCatching {
        (1..3).minOf {
            checkActive()
            val started = System.nanoTime()
            getJson(request("info").timeout(Duration.ofSeconds(5))).getOrThrow()
            checkActive()
            ((System.nanoTime() - started) / 1_000_000L).toInt()
        }
    }

    fun measureUploadBps(bytes: Int = SPEED_TEST_UPLOAD_BYTES): Result<Long> = runCatching {
        checkActive()
        val payload = ByteArray(bytes).also { java.util.Random().nextBytes(it) }
        val request = playerRequest("speedtest/upload").timeout(Duration.ofSeconds(60))
            .header("Content-Type", "application/octet-stream")
            .POST(HttpRequest.BodyPublishers.ofByteArray(payload)).build()
        checkActive()
        val started = System.nanoTime()
        val response = sendRequest(request, HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))
        checkActive()
        val elapsed = System.nanoTime() - started
        val received = parseResponse(response.body(), response.statusCode()).getAsJsonPrimitive("bytes")
        require(received != null && received.isNumber && received.asString == bytes.toString()) { "测速上传字节数不一致" }
        require(elapsed > 0) { "测速时间无效" }
        bytesPerSecond(bytes.toLong(), elapsed)
    }

    private fun bytesPerSecond(bytes: Long, elapsedNanos: Long): Long {
        require(bytes > 0) { "测速没有传输数据" }
        return maxOf(1L, (bytes * 1_000_000_000.0 / maxOf(1L, elapsedNanos)).toLong())
    }

    private fun sendUploadJson(builder: HttpRequest.Builder): JsonObject {
        val response = DmTransferRetry.send { sendRequest(builder.build(), HttpResponse.BodyHandlers.ofString(Charsets.UTF_8)) }
        return parseCheckpointResponse(response.body(), response.statusCode())
    }

    private fun sendCheckpointJson(builder: HttpRequest.Builder): JsonObject {
        checkActive()
        val response = sendRequest(builder.build(), HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))
        checkActive()
        return parseCheckpointResponse(response.body(), response.statusCode())
    }

    fun getSyncChunks(hostId: UUID, sessionId: UUID): Result<DmSyncChunkSnapshot> =
        syncChunksRequest("hosts/$hostId/sync-chunks", sessionId, "GET", null) { json ->
            parseSyncSnapshot(json, mutation = false).snapshot
        }

    fun addSyncChunk(
        hostId: UUID,
        sessionId: UUID,
        expectedRevision: Long,
        playerId: UUID,
        chunk: SyncChunkKey,
    ): Result<DmSyncChunkMutation> = syncChunkMutation(
        hostId, sessionId, expectedRevision, playerId, chunk, "PUT",
    )

    fun removeSyncChunk(
        hostId: UUID,
        sessionId: UUID,
        expectedRevision: Long,
        playerId: UUID,
        chunk: SyncChunkKey,
    ): Result<DmSyncChunkMutation> = syncChunkMutation(
        hostId, sessionId, expectedRevision, playerId, chunk, "DELETE",
    )

    fun removeSyncChunkAsOwner(hostId: UUID, expectedRevision: Long, chunk: SyncChunkKey): Result<DmSyncChunkMutation> =
        runCatching {
            require(expectedRevision >= 0) { "同步区块revision无效" }
            val body = JsonObject().apply {
                addProperty("expectedRevision", expectedRevision)
                add("chunk", chunk.toJson())
            }
            val request = playerRequest("hosts/$hostId/owner/sync-chunks")
                .header("Content-Type", "application/json")
                .method("DELETE", HttpRequest.BodyPublishers.ofString(body.toString(), Charsets.UTF_8))
                .build()
            val response = sendRequest(request, HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))
            checkAuthenticated(response.statusCode())
            val mutation = parseSyncSnapshot(parseSyncResponse(response.body(), response.statusCode()), mutation = true)
            check(mutation.snapshot.chunks.none { it.key == chunk } &&
                (mutation.outcome == DmSyncChunkMutation.Outcome.Removed || mutation.outcome == DmSyncChunkMutation.Outcome.AlreadyAbsent)
            ) { "移除区块标记结果无效" }
            mutation
        }

    private fun getJson(request: HttpRequest.Builder): Result<JsonObject> = runCatching {
        checkActive()
        val response = sendRequest(request.GET().build(), HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))
        checkActive()
        parseResponse(response.body(), response.statusCode())
    }

    private fun syncChunkMutation(
        hostId: UUID,
        sessionId: UUID,
        expectedRevision: Long,
        playerId: UUID,
        chunk: SyncChunkKey,
        method: String,
    ): Result<DmSyncChunkMutation> = runCatching {
        require(expectedRevision >= 0) { "同步区块revision无效" }
        val body = JsonObject().apply {
            addProperty("sessionId", sessionId.toString())
            addProperty("expectedRevision", expectedRevision)
            addProperty("playerId", playerId.toString())
            add("chunk", chunk.toJson())
        }.toString()
        val response = sendRequest(
            request("hosts/$hostId/sync-chunks")
                .header("Content-Type", "application/json")
                .timeout(Duration.ofSeconds(10))
                .method(method, HttpRequest.BodyPublishers.ofString(body, Charsets.UTF_8))
                .build(),
            HttpResponse.BodyHandlers.ofString(Charsets.UTF_8),
        )
        parseSyncSnapshot(parseSyncResponse(response.body(), response.statusCode()), mutation = true)
    }

    private fun <T> syncChunksRequest(
        path: String,
        sessionId: UUID,
        method: String,
        body: String?,
        parse: (JsonObject) -> T,
    ): Result<T> = runCatching {
        val builder = request(path)
            .header("X-DM-Session", sessionId.toString())
            .timeout(Duration.ofSeconds(10))
        if (body == null) builder.method(method, HttpRequest.BodyPublishers.noBody())
        else builder.header("Content-Type", "application/json")
            .method(method, HttpRequest.BodyPublishers.ofString(body, Charsets.UTF_8))
        val response = sendRequest(builder.build(), HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))
        parse(parseSyncResponse(response.body(), response.statusCode()))
    }

    private fun parseSyncResponse(body: String, status: Int): JsonObject {
        val json = runCatching { JsonParser.parseString(body).asJsonObject }
            .getOrElse { throw SyncChunkRequestError("InvalidResponse", "DM服务器返回了无效的同步区块响应", it) }
        if (status != 200) {
            val data = json.get("data")?.takeIf { it.isJsonObject }?.asJsonObject
            throw SyncChunkRequestError(data?.stringOrNull("reason") ?: json.stringOrNull("reason") ?: "Http$status", json.stringOrNull("msg") ?: "DM服务器返回HTTP$status")
        }
        if (json.get("code")?.asInt != 0) {
            val data = json.getAsJsonObject("data")
            val reason = data?.stringOrNull("reason") ?: "RequestFailed"
            throw SyncChunkRequestError(reason, json.stringOrNull("msg") ?: "DM服务器请求失败")
        }
        return json.getAsJsonObject("data")
            ?: throw SyncChunkRequestError("InvalidResponse", "DM服务器缺少同步区块数据")
    }

    private fun parseSyncSnapshot(json: JsonObject, mutation: Boolean): DmSyncChunkMutation =
        runCatching { syncChunkSnapshot(json, mutation) }.getOrElse { error ->
            if (error is SyncChunkRequestError) throw error
            throw SyncChunkRequestError("InvalidResponse", "DM服务器返回了无效的同步区块数据", error)
        }

    private fun syncChunkSnapshot(json: JsonObject, mutation: Boolean): DmSyncChunkMutation {
        listOf("sections", "sectionY", "ownerUuid", "maxPerson").firstOrNull(json::has)?.let {
            throw SyncChunkRequestError("InvalidResponse", "同步区块响应包含旧字段：$it")
        }
        val revision = json.get("revision")?.takeUnless { it.isJsonNull }?.asLong
            ?: throw SyncChunkRequestError("InvalidResponse", "同步区块revision缺失")
        require(revision >= 0) { "同步区块revision无效" }
        val chunksJson = json.getAsJsonArray("chunks")
            ?: throw SyncChunkRequestError("InvalidResponse", "同步区块列表缺失")
        val entries = chunksJson.map { value ->
            val item = value.asJsonObject
            listOf("sectionY", "ownerUuid").firstOrNull(item::has)?.let {
                throw SyncChunkRequestError("InvalidResponse", "同步区块响应包含旧字段：$it")
            }
            val key = SyncChunkKey(
                item.get("dimensionId")?.asString ?: error("同步区块dimensionId缺失"),
                item.get("chunkX")?.asInt ?: error("同步区块chunkX缺失"),
                item.get("chunkZ")?.asInt ?: error("同步区块chunkZ缺失"),
            )
            val ownerText = item.get("ownerId")?.asString ?: throw SyncChunkRequestError("InvalidResponse", "同步区块ownerId缺失")
            val owner = runCatching { UUID.fromString(ownerText) }
                .getOrElse { throw SyncChunkRequestError("InvalidResponse", "同步区块ownerId无效", it) }
            if (owner.toString() != ownerText) {
                throw SyncChunkRequestError("InvalidResponse", "同步区块ownerId格式无效")
            }
            DmSyncChunkEntry(key, owner)
        }
        require(entries.map { it.key }.distinct().size == entries.size) {
            "同步区块响应包含重复坐标"
        }
        val limits = json.getAsJsonObject("limits")
            ?: throw SyncChunkRequestError("InvalidResponse", "同步区块限制缺失")
        if (limits.has("maxPerson")) {
            throw SyncChunkRequestError("InvalidResponse", "同步区块限制包含旧字段：maxPerson")
        }
        val maxTotalLong = limits.get("maxTotal")?.asLong ?: error("同步区块maxTotal缺失")
        require(maxTotalLong in 1..Int.MAX_VALUE.toLong()) {
            "同步区块限制无效"
        }
        val maxTotal = maxTotalLong.toInt()
        val snapshot = DmSyncChunkSnapshot(revision, entries.toList(), DmSyncChunkLimits(maxTotal))
        val outcome = if (mutation) json.stringOrNull("outcome")?.let {
            runCatching { DmSyncChunkMutation.Outcome.valueOf(it) }
                .getOrElse { throw SyncChunkRequestError("InvalidResponse", "同步区块操作结果无效", it) }
        } ?: throw SyncChunkRequestError("InvalidResponse", "同步区块操作结果缺失") else null
        return DmSyncChunkMutation(snapshot, outcome ?: DmSyncChunkMutation.Outcome.AlreadyAbsent)
    }

    private fun SyncChunkKey.toJson(): JsonObject = JsonObject().apply {
        addProperty("dimensionId", dimensionId)
        addProperty("chunkX", chunkX)
        addProperty("chunkZ", chunkZ)
    }

    private fun <T> sendRequest(request: HttpRequest, handler: HttpResponse.BodyHandler<T>): HttpResponse<T> {
        val accelerated = config.master ?: return client.send(request, handler)
        val path = accelerated.relativize(request.uri())
        if (path.isAbsolute || accelerated == config.baseUri) return client.send(request, handler)
        val response = try {
            client.send(request, handler)
        } catch (error: java.io.IOException) {
            checkActive()
            if (error is java.nio.file.FileSystemException) throw error
            config.useDirectMaster()
            logger.warn("DM加速连接失败，切换直连", error)
            // Only replay reads or failures before a connection was established.
            // Checkpoint writes already have a receipt-aware retry path.
            if (request.method() != "GET" && error !is java.net.ConnectException &&
                error !is java.net.http.HttpConnectTimeoutException) throw error
            null
        }
        if (response != null) {
            if (response.statusCode() != 502 && response.statusCode() != 504) return response
            config.useDirectMaster()
            (response.body() as? java.io.InputStream)?.close()
            // Let DmTransferRetry check the last receipt before retrying an upload.
            if (request.method() != "GET") throw java.io.IOException("DM加速线路返回HTTP${response.statusCode()}，切换直连")
        }
        checkActive()
        val direct = HttpRequest.newBuilder(request) { _, _ -> true }.uri(config.baseUri.resolve(path)).build()
        return client.send(direct, handler)
    }

    private fun request(path: String): HttpRequest.Builder = HttpRequest.newBuilder(
        config.transport.resolve(path.trimStart('/')),
    ).timeout(Duration.ofSeconds(10))

    /** For routes any logged-in player may use; session routes prove themselves with their session id instead. */
    private fun playerRequest(path: String): HttpRequest.Builder {
        checkActive()
        val ticket = tickets.apiTicket().getOrThrow()
        checkActive()
        return request(path).header("Authorization", "Bearer $ticket")
    }

    private fun checkAuthenticated(status: Int) {
        if (status == 401) {
            tickets.invalidateApiTicket()
            throw IllegalStateException("账号验证失败，请稍后再试")
        }
    }

    private fun checkpointJson(path: String, sessionId: UUID): JsonObject {
        val response = DmTransferRetry.send {
            sendRequest(
                request(path).header("X-DM-Session", sessionId.toString()).timeout(Duration.ofSeconds(10)).GET().build(),
                HttpResponse.BodyHandlers.ofString(Charsets.UTF_8),
            )
        }
        return parseCheckpointResponse(response.body(), response.statusCode())
    }

    private fun parseCheckpointResponse(body: String, status: Int): JsonObject {
        checkAuthenticated(status)
        val json = JsonParser.parseString(body).asJsonObject
        if (status != 200 || json.get("code")?.asInt != 0) {
            val data = json.get("data")?.takeIf { it.isJsonObject }?.asJsonObject
            throw SyncChunkRequestError(data?.stringOrNull("reason") ?: json.stringOrNull("reason") ?: "Http$status", json.stringOrNull("msg") ?: "DM服务器请求失败")
        }
        return json.getAsJsonObject("data") ?: JsonObject()
    }

    private fun parseResponse(body: String, status: Int): JsonObject {
        checkAuthenticated(status)
        if (status != 200) throw DmHttpStatusException(status)
        val json = JsonParser.parseString(body).asJsonObject
        require(json.get("code")?.asInt == 0) { json.get("msg")?.asString ?: "DM服务器请求失败" }
        return json.getAsJsonObject("data") ?: JsonObject()
    }

    private fun hostInfo(json: JsonObject): DmHostInfo {
        val id = UUID.fromString(json.get("id").asString)
        return DmHostInfo(
            id,
            json.get("name").asString,
            json.stringOrNull("state"),
            json.intOrNull("gamePort"),
            json.stringOrNull("checkpointCycleId")?.let(UUID::fromString),
            json.stringOrNull("takeover"),
            json.stringOrNull("modFingerprint"),
            json.stringOrNull("creatorId")?.let(UUID::fromString),
            json.stringOrNull("lastHostId")?.let(UUID::fromString),
            json.stringOrNull("modpackId")?.let(UUID::fromString),
            json.stringOrNull("packVer"),
            json.get("checkpointSequence")?.asLong ?: 0,
            json.stringOrNull("checkpointManifestSha1"),
            json.stringOrNull("modpackSource") ?: "v1",
            json.stringOrNull("modpackVersionId")?.let(UUID::fromString),
            json.intOrNull("modpackRevId"),
        )
    }

    private class ProgressInputStream(
        input: java.io.InputStream,
        private val progress: (Long) -> Unit,
    ) : FilterInputStream(input) {
        private var read: Long = 0

        override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            val count = super.read(buffer, offset, length)
            if (count > 0) {
                read += count
                progress(read)
            }
            return count
        }

        override fun read(): Int {
            val value = super.read()
            if (value >= 0) {
                read++
                progress(read)
            }
            return value
        }
    }

    private fun JsonObject.stringOrNull(name: String): String? = get(name)?.takeUnless { it.isJsonNull }?.asString
    private fun JsonObject.intOrNull(name: String): Int? = get(name)?.takeUnless { it.isJsonNull }?.asInt

    private companion object {
        val logger = org.slf4j.LoggerFactory.getLogger(DmHttpClient::class.java)
        // Credentials and endpoints belong to each request, only the transport is shared.
        val client: HttpClient = HttpClient.newBuilder().connectTimeout(Duration.ofSeconds(5))
            .followRedirects(HttpClient.Redirect.NEVER).build()
        const val SPEED_TEST_UPLOAD_BYTES = 512 * 1024
    }
}

internal fun JsonObject.asVersion() = Version(
    get("sequence").asString.toUInt(), UUID.fromString(get("cycleId").asString),
    java.util.HexFormat.of().parseHex(get("manifestSha1").asString),
)

internal fun Version.json() = JsonObject().apply {
    addProperty("sequence", sequence.toLong())
    addProperty("cycleId", cycle.toString())
    addProperty("manifestSha1", java.util.HexFormat.of().formatHex(digest))
}

internal fun DmHostInfo.version() = Version(
    checkpointSequence.also { require(it in 1..UInt.MAX_VALUE.toLong()) }.toUInt(),
    requireNotNull(checkpointCycleId), java.util.HexFormat.of().parseHex(requireNotNull(checkpointManifestSha1)),
)
