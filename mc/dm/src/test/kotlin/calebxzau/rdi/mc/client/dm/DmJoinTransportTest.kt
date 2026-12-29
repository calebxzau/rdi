package calebxzau.rdi.mc.client.dm

import io.netty.channel.ChannelException
import io.netty.handler.codec.DecoderException
import io.netty.handler.timeout.ReadTimeoutException
import java.io.IOException
import java.net.ConnectException
import java.net.URI
import java.net.UnknownHostException
import java.nio.channels.UnresolvedAddressException
import java.util.UUID
import java.util.concurrent.CompletionException
import java.util.concurrent.ExecutionException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DmJoinTransportTest {
    @Test
    fun closedBeforeChannelInactiveStillHonorsTerminalOutcomes() {
        val early = DmJoinTransport()
        assertFalse(early.networkFailure(channelClosed = false))
        assertTrue(early.networkFailure(channelClosed = true))
        early.failed(null)
        assertTrue(early.networkFailure(channelClosed = true))
        for (finish in listOf<(DmJoinTransport) -> Unit>(
            { it.disconnect() }, { it.receivedPacket() }, { it.failed(DecoderException(ConnectException())) },
        )) {
            val attempt = DmJoinTransport()
            finish(attempt)
            assertFalse(attempt.networkFailure(channelClosed = true))
            attempt.failed(null)
            assertFalse(attempt.networkFailure(channelClosed = true))
        }
    }

    @Test
    fun onlyTransportWrappersCanExposeAnEarlyNetworkError() {
        val wrapped = CompletionException(ExecutionException(ChannelException(ConnectException())))
        assertTrue(DmJoinTransport.isNetworkError(wrapped))
        assertTrue(DmJoinTransport.isNetworkError(IOException(UnknownHostException())))
        assertTrue(DmJoinTransport.isNetworkError(ChannelException(UnresolvedAddressException())))
        assertFalse(DmJoinTransport.isNetworkError(IllegalArgumentException(wrapped)))
        assertFalse(DmJoinTransport.isNetworkError(DecoderException(wrapped)))
        assertFalse(DmJoinTransport.isNetworkError(IllegalStateException("认证拒绝", wrapped)))
        val first = IOException()
        val second = IOException(first)
        first.initCause(second)
        assertFalse(DmJoinTransport.isNetworkError(first))
        var deep: Throwable = ConnectException()
        repeat(8) { deep = IOException(deep) }
        assertFalse(DmJoinTransport.isNetworkError(deep))
    }

    @Test
    fun onlyEarlyNetworkFailuresAllowRetry() {
        assertTrue(DmJoinTransport.isNetworkError(ConnectException()))
        assertFalse(DmJoinTransport.isNetworkError(IllegalArgumentException()))
        for (error in listOf(null, ReadTimeoutException.INSTANCE, ConnectException())) {
            val early = DmJoinTransport()
            early.failed(error)
            early.disconnect() // Vanilla closes the channel after a transport error.
            assertTrue(early.networkFailure())

            val refused = DmJoinTransport()
            refused.receivedPacket()
            refused.failed(error)
            assertFalse(refused.networkFailure())

            val cancelled = DmJoinTransport()
            cancelled.disconnect()
            cancelled.failed(error)
            assertFalse(cancelled.networkFailure())
        }
        val protocol = DmJoinTransport()
        protocol.failed(IllegalArgumentException())
        protocol.failed(null)
        assertFalse(protocol.networkFailure())

        val latePacket = DmJoinTransport()
        latePacket.failed(ConnectException())
        latePacket.receivedPacket()
        assertFalse(latePacket.networkFailure())

        val lateProtocolError = DmJoinTransport()
        lateProtocolError.failed(null)
        lateProtocolError.failed(DecoderException(ConnectException()))
        assertFalse(lateProtocolError.networkFailure())
    }

    @Test
    fun directRetryPreservesLogicalPortAndUsesFreshTicketOnlyOnce() {
        val id = UUID.fromString("019b93c4-7e00-7000-8000-000000000001")
        val direct = DmEndpoint.parse("[::1]:15567").getOrThrow()
        val accelerated = DmJoinTarget(
            id, DmConfig(URI("https://master.test/")), "forwarder.test", 32847, 35001, "房间",
            "forwarder.test:35001", "first", null, direct,
        )
        var requests = 0
        val tickets = DmTicketClient({ audience, host ->
            assertEquals(DmTicketAudience.Join, audience)
            assertEquals(id, host)
            requests++
            Result.success("fresh")
        })
        val retry = accelerated.retryDirect(tickets)
        assertEquals("::1", retry.host)
        assertEquals(15567, retry.port)
        assertEquals(35001, retry.routePort)
        assertEquals("[::1]:35001", retry.address)
        assertEquals("fresh", retry.joinTicket)
        assertNull(retry.direct)
        assertFailsWith<IllegalArgumentException> { retry.retryDirect(tickets) }
        assertEquals(1, requests)
    }
}
