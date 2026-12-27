package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertTrue

class LauncherSyncChunkTransportTest {
    private val host = UUID.fromString("018f0000-0000-7000-8000-000000000001")
    private val session = UUID.fromString("018f0000-0000-7000-8000-000000000002")
    private val player = UUID.fromString("018f0000-0000-7000-8000-000000000003")
    private val key = SyncChunkKey("minecraft:overworld", -3, 8)

    @Test
    fun sendsGatewayAndFrozenRevisionAndUsesConfirmedOwner() {
        val transport = LauncherSyncChunkTransport { method, hostId, arguments ->
            assertEquals(host, hostId)
            assertEquals("dm.chunks.add", method)
            assertEquals(Json.parseToJsonElement("""
                {"sessionId":"$session","expectedRevision":4,"playerId":"$player",
                 "chunk":{"dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":8}}
            """), arguments)
            Json.parseToJsonElement("""
                {"revision":5,"limits":{"maxTotal":12},"outcome":"AlreadyPresent",
                 "chunks":[{"dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":8,"ownerId":"$player"}]}
            """).jsonObject
        }
        val result = transport.add(host, session, 4, player, key).getOrThrow()
        assertEquals(DmSyncChunkMutation.Outcome.AlreadyPresent, result.outcome)
        assertEquals(5L, result.snapshot.revision)
        assertEquals(12, result.snapshot.limits.maxTotal)
        assertEquals(DmSyncChunkEntry(key, player), result.snapshot.chunks.single())
    }

    @Test
    fun rejectsInvalidSnapshotAndPreservesOwnershipFailure() {
        val transport = LauncherSyncChunkTransport { method, _, _ ->
            val reply = when (method) {
                "dm.chunks.get" -> """{"revision":-1,"limits":{"maxTotal":12},"chunks":[]}"""
                "dm.chunks.remove" -> """{"reason":"OwnedByOther","message":"owner mismatch"}"""
                else -> error("unexpected method")
            }
            Json.parseToJsonElement(reply).jsonObject
        }
        assertTrue(transport.get(host, session).isFailure)
        val error = transport.remove(host, session, 4, player, key).exceptionOrNull()
        assertEquals("OwnedByOther", assertIs<SyncChunkRequestError>(error).reason)
    }
}
