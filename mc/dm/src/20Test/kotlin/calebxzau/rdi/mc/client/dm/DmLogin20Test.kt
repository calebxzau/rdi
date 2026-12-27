package calebxzau.rdi.mc.client.dm

import com.sun.net.httpserver.HttpServer
import io.netty.buffer.Unpooled
import io.netty.handler.codec.EncoderException
import net.minecraft.SharedConstants
import net.minecraft.client.multiplayer.ServerData
import net.minecraft.network.ConnectionProtocol
import net.minecraft.network.FriendlyByteBuf
import net.minecraft.network.protocol.handshake.ClientIntentionPacket
import net.minecraft.network.protocol.login.ServerboundHelloPacket
import java.net.InetSocketAddress
import java.net.URI
import java.util.Optional
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue

class DmLogin20Test {
    private val host = UUID.fromString("019a4da0-6cc0-7524-9526-b68bfa75bb87")
    private val player = UUID.fromString("019a4da0-6cc0-7524-9526-b68bfa75bb88")
    private val session = UUID.fromString("019a4da0-6cc0-7524-9526-b68bfa75bb89")

    @Test
    fun `two attempts on the same gateway use independent routes and tickets`() {
        SharedConstants.tryDetectVersion()
        val first = DmServerData("甲", "gateway.test:35001", 35001, host, "first.ticket")
        val second = DmServerData("乙", "gateway.test:35002", 35002, player, "second.ticket")
        val ordinary = ServerData("普通房间", first.ip, false)
        val tunnel = 15567
        val fallback = 25565

        assertEquals(35002, wirePort(second, fallback))
        assertEquals(fallback, wirePort(ordinary, fallback))
        assertEquals(35001, wirePort(first, fallback))
        assertEquals(fallback, wirePort(null, fallback))
        assertEquals(tunnel, DmEndpoint.parse("gateway.test:$tunnel").getOrThrow().port)

        assertFalse(first.ticketUsed)
        assertEquals("second.ticket", second.takeJoinTicket())
        assertNull(second.takeJoinTicket())
        assertFalse(first.ticketUsed)
        assertEquals("first.ticket", first.takeJoinTicket())
        assertTrue(first.ticketUsed)
        assertNull(first.takeJoinTicket())
    }

    private fun wirePort(data: ServerData?, fallback: Int): Int {
        val packet = ClientIntentionPacket("gateway.test", DmLoginWire20.routePort(data, fallback), ConnectionProtocol.LOGIN)
        val buffer = FriendlyByteBuf(Unpooled.buffer())
        try {
            packet.write(buffer)
            assertEquals(SharedConstants.getCurrentVersion().protocolVersion, buffer.readVarInt())
            // Forge appends its own version marker to the host before writing the logical port.
            assertEquals("gateway.test", buffer.readUtf(255).substringBefore('\u0000'))
            val port = buffer.readUnsignedShort()
            assertEquals(ConnectionProtocol.LOGIN.id, buffer.readVarInt())
            assertFalse(buffer.isReadable)
            return port
        } finally {
            buffer.release()
        }
    }

    @Test
    fun `ordinary hello bytes stay vanilla and DM adds precisely one bounded ticket`() {
        for (profile in listOf(Optional.empty(), Optional.of(player))) {
            val packet = ServerboundHelloPacket("访客", profile)
            val buffer = FriendlyByteBuf(Unpooled.buffer())
            try {
                packet.write(buffer)
                val vanilla = ByteArray(buffer.readableBytes())
                buffer.getBytes(0, vanilla)
                DmLoginWire20.writeTicket(buffer, null)
                assertEquals(vanilla.size, buffer.readableBytes())
                val decoded = ServerboundHelloPacket(buffer)
                assertEquals(packet, decoded)
                assertNull(DmLoginWire20.readTicket(buffer))
                buffer.clear()
                packet.write(buffer)
                DmLoginWire20.writeTicket(buffer, "one.use")
                val prefix = ByteArray(vanilla.size)
                buffer.getBytes(0, prefix)
                assertContentEquals(vanilla, prefix)
                assertEquals(packet, ServerboundHelloPacket(buffer))
                assertEquals("one.use", DmLoginWire20.readTicket(buffer))
                assertFalse(buffer.isReadable)
                assertFailsWith<EncoderException> {
                    DmLoginWire20.writeTicket(buffer, "a".repeat(DmJoinTicketVerifier.MAX_TICKET_CHARS + 1))
                }
            } finally {
                buffer.release()
            }
        }
    }

    @Test
    fun `membership response cannot authorize a guest after the host reconnects`() {
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val pending = CountDownLatch(1)
        val release = CountDownLatch(1)
        val request = CompletableFuture<String>()
        server.createContext("/hosts/$host/session/members/$player") { exchange ->
            request.complete(exchange.requestHeaders.getFirst("X-DM-Session"))
            pending.countDown()
            try {
                check(release.await(5, TimeUnit.SECONDS))
                val body = """{"code":0,"data":true}""".toByteArray()
                exchange.sendResponseHeaders(200, body.size.toLong())
                exchange.responseBody.use { it.write(body) }
            } finally {
                exchange.close()
            }
        }
        server.start()
        try {
            val config = DmConfig(URI("http://127.0.0.1:${server.address.port}/"))
            val original = DmHostService.JoinSession(host, config, session)
            val active = AtomicReference(original)
            val guest = DmJoinCheck.Allowed(player, "访客")
            val result = CompletableFuture.supplyAsync { DmJoinGate.verifyMember(original, guest, active::get) }
            assertTrue(pending.await(5, TimeUnit.SECONDS))
            assertEquals(session.toString(), request.get(5, TimeUnit.SECONDS))
            active.set(original.copy(sessionId = player))
            release.countDown()
            assertIs<DmJoinCheck.Refused>(result.get(5, TimeUnit.SECONDS))
            active.set(original)
            assertSame(guest, DmJoinGate.verifyMember(original, guest, active::get))
        } finally {
            release.countDown()
            server.stop(0)
        }
    }
}
