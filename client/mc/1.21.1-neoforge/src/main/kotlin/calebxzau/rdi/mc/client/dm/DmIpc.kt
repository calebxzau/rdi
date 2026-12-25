package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.ipc.GameIpc
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import org.slf4j.LoggerFactory
import java.util.UUID

/** Read-only bridge. The game remains the sole owner of the DM cache, tunnel and uploads. */
internal object DmIpc {
    private val logger = LoggerFactory.getLogger(DmIpc::class.java)
    data class Session(
        val host: UUID, val session: UUID?, val generation: Long, val leaving: Boolean, val state: DmHostService.State,
    )

    fun hosting() = DmHostService.hosting()

    fun query(json: String): String {
        val request = JsonParser.parseString(json).asJsonObject
        val current = DmHostService.ipcSession()
        request["sessionId"]?.let { require(current?.session?.toString() == it.asString) { "房间会话已切换" } }
        return JsonObject().apply {
            addProperty("hosting", current != null)
            addProperty("writer", "game")
            addProperty("layout", "1.21.1")
            if (current != null) {
                addProperty("hostId", current.host.toString())
                addProperty("sessionId", current.session?.toString())
                addProperty("generation", current.generation)
                addProperty("leaving", current.leaving)
                addProperty("state", current.state.name)
            }
        }.toString()
    }

    // Called only on the recovery worker while the game holds the offline lease.
    // The local decoder and player decision still determine whether to restore.
    @OptIn(kotlin.uuid.ExperimentalUuidApi::class)
    fun inspect(cache: DmWorldCache, meta: DmWorldSession.Meta, bytes: Long) {
        if (System.getProperty("rdi.ipc.port") == null) return
        val upload = requireNotNull(meta.upload)
        val operation = kotlin.uuid.Uuid.generateV7().toString()
        val request = JsonObject().apply {
            addProperty("operationId", operation)
            addProperty("hostId", cache.hostId.toString())
            addProperty("accountId", cache.account.toString())
            addProperty("origin", cache.origin)
            add("base", meta.confirmed.json())
            add("target", upload.target.json())
            addProperty("bytes", bytes)
            addProperty("sha1", upload.sha)
        }
        try {
            val reply = JsonParser.parseString(GameIpc.callDm("dm.inspect", request.toString()).get()).asJsonObject
            check(reply["operationId"].asString == operation && reply["hostId"].asString == cache.hostId.toString())
            check(reply["verified"].asBoolean && reply["target"] == upload.target.json() && reply["bytes"].asLong == bytes)
            logger.info("Launcher verified frozen DM upload {} for {}", operation, cache.hostId)
        } catch (error: InterruptedException) {
            Thread.currentThread().interrupt()
            throw error
        } catch (error: Exception) {
            logger.warn("Launcher inspection unavailable, retaining local DM recovery checks", error)
        }
    }

    fun progress(phase: String, sync: String = "unknown", remainingMs: Long = 0) {
        if (System.getProperty("rdi.ipc.port") == null) return
        GameIpc.progress(phase, sync, remainingMs).whenComplete { _, error ->
            if (error != null) logger.warn("Cannot deliver game shutdown progress {}", phase, error)
        }
    }
}
