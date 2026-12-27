package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.dm.DmIpc
import calebxzau.rdi.mc.dm.DmBridge
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import java.util.UUID

/** Called on the controller's background executor. Each transport belongs to one game session. */
internal class LauncherSyncChunkTransport(
    private val request: (String, UUID, JsonObject) -> JsonObject,
) : DmSyncChunkSessionController.Transport {
    constructor(ipc: DmBridge.Session) : this({ method, hostId, arguments ->
        DmIpc.operation(ipc, method, hostId, arguments)
    })

    override fun get(hostId: UUID, sessionId: UUID) = runCatching {
        val arguments = buildJsonObject { put("sessionId", sessionId.toString()) }
        request("dm.chunks.get", hostId, arguments).snapshot()
    }

    override fun add(hostId: UUID, sessionId: UUID, revision: Long, playerId: UUID, chunk: SyncChunkKey) =
        mutate("dm.chunks.add", hostId, sessionId, revision, playerId, chunk)

    // The launcher derives creator moderation from its own bound account and snapshot.
    override fun remove(hostId: UUID, sessionId: UUID, revision: Long, playerId: UUID, chunk: SyncChunkKey, asOwner: Boolean) =
        mutate("dm.chunks.remove", hostId, sessionId, revision, playerId, chunk)

    private fun mutate(
        method: String,
        hostId: UUID,
        sessionId: UUID,
        revision: Long,
        playerId: UUID,
        chunk: SyncChunkKey,
    ) = runCatching {
        val arguments = buildJsonObject {
            put("sessionId", sessionId.toString())
            put("expectedRevision", revision)
            put("playerId", playerId.toString())
            putJsonObject("chunk") {
                put("dimensionId", chunk.dimensionId)
                put("chunkX", chunk.chunkX)
                put("chunkZ", chunk.chunkZ)
            }
        }
        val reply = request(method, hostId, arguments)
        DmSyncChunkMutation(reply.snapshot(), DmSyncChunkMutation.Outcome.valueOf(reply.getValue("outcome").jsonPrimitive.content))
    }

    private fun JsonObject.snapshot(): DmSyncChunkSnapshot {
        this["reason"]?.let {
            throw SyncChunkRequestError(it.jsonPrimitive.content, getValue("message").jsonPrimitive.content)
        }
        val entries = getValue("chunks").jsonArray.map { element ->
            val item = element.jsonObject
            val key = SyncChunkKey(
                item.getValue("dimensionId").jsonPrimitive.content,
                item.getValue("chunkX").jsonPrimitive.int,
                item.getValue("chunkZ").jsonPrimitive.int,
            )
            DmSyncChunkEntry(key, UUID.fromString(item.getValue("ownerId").jsonPrimitive.content))
        }
        return DmSyncChunkSnapshot(
            getValue("revision").jsonPrimitive.long,
            entries,
            DmSyncChunkLimits(getValue("limits").jsonObject.getValue("maxTotal").jsonPrimitive.int),
        )
    }
}
