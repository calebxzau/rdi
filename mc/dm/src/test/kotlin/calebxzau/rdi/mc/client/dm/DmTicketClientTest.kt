package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.ipc.GameIpc
import com.google.gson.JsonParser
import java.io.IOException
import java.net.URI
import java.util.Base64
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeoutException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertTrue

class DmTicketClientTest {
    private val minute = 60L * 1_000_000_000
    private val room: UUID = UUID.fromString("01a1805e-32ec-7129-ac00-1e7dd4b4d153")
    private var now = 0L
    private val requests = mutableListOf<Pair<DmTicketAudience, UUID?>>()
    private var answer: () -> Result<String> = { Result.success("ticket-${requests.size}") }
    private val client = DmTicketClient(
        fetch = { audience, target ->
            requests += audience to target
            answer()
        },
        nanoTime = { now },
    )

    @Test
    fun anApiTicketIsReusedUntilHalfItsLifetime() {
        assertEquals("ticket-1", client.apiTicket().getOrThrow())
        now += 14 * minute
        assertEquals("ticket-1", client.apiTicket().getOrThrow())
        now += 2 * minute
        assertEquals("ticket-2", client.apiTicket().getOrThrow())
        assertEquals(listOf<Pair<DmTicketAudience, UUID?>>(DmTicketAudience.Api to null, DmTicketAudience.Api to null), requests)
    }

    @Test
    fun theCurrentTicketKeepsWorkingWhileTheRdiMasterIsAway() {
        client.apiTicket().getOrThrow()
        answer = { Result.failure(java.io.IOException("connection refused")) }

        now += 20 * minute
        assertEquals("ticket-1", client.apiTicket().getOrThrow())

        now += 10 * minute
        assertIs<java.io.IOException>(client.apiTicket().exceptionOrNull())
    }

    @Test
    fun anExpiredLoginIsReportedEvenWithAUsableTicket() {
        client.apiTicket().getOrThrow()
        answer = { Result.failure(DmLoginExpiredException()) }
        now += 20 * minute
        assertIs<DmLoginExpiredException>(client.apiTicket().exceptionOrNull())
    }

    @Test
    fun aMalformedReplyOrMismatchedTicketCannotReuseThePreviousLogin() {
        client.apiTicket().getOrThrow()
        now += 20 * minute
        answer = { parseTicketResponse("{}") }
        assertIs<IllegalArgumentException>(client.apiTicket().exceptionOrNull())
        answer = { Result.failure(IllegalArgumentException("DM票据与启动账号不符")) }
        assertIs<IllegalArgumentException>(client.apiTicket().exceptionOrNull())
        answer = { Result.failure(java.io.IOException("offline")) }
        assertIs<java.io.IOException>(client.apiTicket().exceptionOrNull())
    }

    @Test
    fun aRefusedTicketIsNotUsedAgain() {
        client.apiTicket().getOrThrow()
        client.invalidateApiTicket()
        assertEquals("ticket-2", client.apiTicket().getOrThrow())
    }

    @Test
    fun roomTicketsAreNeverReused() {
        assertEquals("ticket-1", client.joinTicket(room).getOrThrow())
        assertEquals("ticket-2", client.joinTicket(room).getOrThrow())
        assertEquals("ticket-3", client.tunnelTicket(room).getOrThrow())
        assertEquals(
            listOf<Pair<DmTicketAudience, UUID?>>(DmTicketAudience.Join to room, DmTicketAudience.Join to room, DmTicketAudience.Tunnel to room),
            requests,
        )
    }

    @Test
    fun onlyTicketOrExpiredLoginRepliesAreAccepted() {
        assertEquals("abc", parseTicketResponse("""{"ticket":"abc"}""").getOrThrow())
        assertFailsWith<DmLoginExpiredException> { parseTicketResponse("""{"loginExpired":true}""").getOrThrow() }
        for (invalid in listOf(
            "<html>", "{}", """{"ticket":null}""", """{"ticket":42}""", """{"ticket":" "}""",
            """{"loginExpired":false}""", """{"loginExpired":"true"}""",
            """{"loginExpired":true,"ticket":"abc"}""", """{"code":0,"data":"abc"}""",
        )) {
            assertIs<IllegalArgumentException>(parseTicketResponse(invalid).exceptionOrNull())
        }
    }

    @Test
    fun ticketCapabilityRequiresTheSessionFeature() {
        val offered = setOf("dm.session.v1", "dm.ticket.v1")
        assertEquals(offered, GameIpc.negotiatedFeatures(offered, offered))
        assertEquals(emptySet(), GameIpc.negotiatedFeatures(offered, setOf("dm.ticket.v1")))
        assertEquals(setOf("dm.session.v1"), GameIpc.negotiatedFeatures(offered, setOf("dm.session.v1")))
        assertEquals(emptySet(), GameIpc.negotiatedFeatures(emptySet(), offered))
    }

    @Test
    fun launcherReceivesOnlyThisAccountOriginAudienceAndHost() {
        val account = UUID.fromString("01a2ce8b-d541-7345-8abc-5f23ac19105f")
        val config = DmConfig.fromSystemProperty(
            "https://primary.example:15566", null, "https://accelerated.example", null,
        ).getOrThrow()!!
        for (audience in DmTicketAudience.entries) {
            val host = if (audience == DmTicketAudience.Api) null else room
            val claims = com.google.gson.JsonObject().apply {
                addProperty("v", 1)
                addProperty("aud", audience.wireName)
                addProperty("sub", account.toString())
                addProperty("room", host?.toString())
            }.toString()
            val ticket = Base64.getUrlEncoder().withoutPadding().encodeToString(claims.toByteArray()) + ".sig"
            val result = requestTicket(account, config.baseUri, audience, host) { method, json ->
                assertEquals("dm.ticket", method)
                val request = JsonParser.parseString(json).asJsonObject
                assertEquals(setOf("accountId", "origin", "aud", "hostId"), request.keySet())
                assertEquals(account.toString(), request["accountId"].asString)
                assertEquals("https://primary.example:15566/", request["origin"].asString)
                assertEquals(audience.wireName, request["aud"].asString)
                assertEquals(host?.toString(), request["hostId"].takeUnless { it.isJsonNull }?.asString)
                CompletableFuture.completedFuture("""{"ticket":"$ticket"}""")
            }
            assertEquals(ticket, result.getOrThrow())
        }
    }

    @Test
    fun expiredDisconnectedAndTimedOutRequestsFailExplicitly() {
        val origin = URI("https://primary.example:15566/")
        val account = UUID.randomUUID()
        fun request(reply: CompletableFuture<String>) =
            requestTicket(account, origin, DmTicketAudience.Api, null) { _, _ -> reply }
        val expired = request(CompletableFuture.completedFuture("""{"loginExpired":true}"""))
        assertIs<DmLoginExpiredException>(expired.exceptionOrNull())
        val offline = request(CompletableFuture.failedFuture(IOException("启动器通信已断开")))
        assertTrue(offline.exceptionOrNull()?.message.orEmpty().contains("断开"))
        val timeout = request(CompletableFuture.failedFuture(TimeoutException()))
        assertTrue(timeout.exceptionOrNull()?.message.orEmpty().contains("超时"))

        val wrongPlayer = """{"v":1,"aud":"api","sub":"$room"}"""
        val wrongTicket = Base64.getUrlEncoder().withoutPadding().encodeToString(wrongPlayer.toByteArray()) + ".sig"
        assertIs<IllegalArgumentException>(
            request(CompletableFuture.completedFuture("""{"ticket":"$wrongTicket"}""")).exceptionOrNull(),
        )
    }
}
