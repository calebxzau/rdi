package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Version
import com.sun.net.httpserver.HttpServer
import java.io.DataInputStream
import java.io.DataOutputStream
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.URI
import java.nio.file.Path
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class DmRoutingTest {
    @Test
    fun transportDoesNotChangeWorldIdentity() {
        val origin = "https://rdi.calebxzhou.cn:15566"
        val routed = DmConfig.fromSystemProperty(origin, null, "https://rdidmbk.calebxzhou.cn", "frp-leg.com:32847").getOrThrow()!!
        val direct = DmConfig.fromSystemProperty(origin, null, null, null).getOrThrow()!!
        val id = newCycle()
        val account = newCycle()
        fun cache(config: DmConfig) = DmWorldCache(Path.of("."), id, config, account)
        assertEquals(cache(direct).root, cache(routed).root)
        assertEquals(cache(direct).origin, cache(routed).origin)
        assertEquals("https://rdidmbk.calebxzhou.cn/", routed.transport.toString())
        assertEquals(32847, routed.gateway?.port)
        assertEquals("frp-leg.com:42", routed.gateway?.gameAddress(42))
        assertTrue(DmConfig.fromSystemProperty(origin, null, "http://other", null).isFailure)
        assertTrue(DmConfig.fromSystemProperty(origin, null, null, "test:0").isFailure)
    }

    @Test
    fun masterFallbackPreservesAuthenticationAndDoesNotReplayAmbiguousWrites() {
        val direct = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val accelerated = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val reads = AtomicInteger()
        val writes = AtomicInteger()
        val id = newCycle()
        direct.createContext("/hosts/$id") { exchange ->
            exchange.use {
                if (it.requestMethod == "GET" && it.requestHeaders.getFirst("Authorization") == "Bearer test") {
                    reads.incrementAndGet()
                } else {
                    writes.incrementAndGet()
                }
                val bytes = """{"code":0,"data":{"id":"$id","name":"local"}}""".toByteArray()
                it.sendResponseHeaders(200, bytes.size.toLong())
                it.responseBody.write(bytes)
            }
        }
        accelerated.createContext("/") { exchange -> exchange.use { it.sendResponseHeaders(502, -1) } }
        direct.start()
        accelerated.start()
        try {
            val origin = URI("http://127.0.0.1:${direct.address.port}/")
            val config = DmConfig(origin, master = URI("http://127.0.0.1:${accelerated.address.port}/"))
            val tickets = DmTicketClient({ _, _ -> Result.success("test") })
            val client = DmHttpClient(config, tickets)
            assertEquals(id, client.getHost(id).getOrThrow().id)
            assertEquals(1, reads.get())
            assertEquals(origin, config.transport)
            val second = config.copy()
            assertTrue(DmHttpClient(second, tickets).announceLeaving(id, newCycle()).isFailure)
            assertEquals(origin, second.transport)
            assertEquals(0, writes.get())
        } finally {
            accelerated.stop(0)
            direct.stop(0)
        }
    }

    @Test
    fun tunnelRetriesTheDirectAddressAndAttachesOnTheSameRoute() {
        val loopback = java.net.InetAddress.getByName("127.0.0.1")
        fun endpoint(server: ServerSocket) = DmEndpoint.parse("127.0.0.1:${server.localPort}").getOrThrow()
        val host = newCycle()
        val session = newCycle()
        val ready = CompletableFuture<UUID>()
        ServerSocket(0, 2, loopback).use { server ->
            ServerSocket(0, 1, loopback).use { local ->
                val failed = ServerSocket(0, 1, loopback).use { endpoint(it) }
                val tunnel = DmHostTunnel(
                    base = { Version(1u, newCycle(), ByteArray(20)) },
                    endpoint = failed,
                    direct = endpoint(server),
                    hostId = host,
                    targetPort = local.localPort,
                    tickets = DmTicketClient({ _, _ -> Result.success("test") }),
                    listener = object : DmHostTunnel.Listener {
                        override fun onReady(session: UUID, gamePort: Int) { ready.complete(session) }
                        override fun onRetry(attempt: Int, reason: String) = Unit
                        override fun onTerminal(failure: DmHostTunnel.TerminalFailure) {
                            ready.completeExceptionally(IllegalStateException(failure.message))
                        }
                    },
                )
                server.soTimeout = 10_000
                try {
                    tunnel.start()
                    server.accept().use { control ->
                        control.soTimeout = 5000
                        val input = DataInputStream(control.getInputStream())
                        assertEquals("DMG2", input.readNBytes(4).decodeToString())
                        assertEquals(DmProtocol.ROLE_CONTROL, input.readUnsignedByte())
                        assertEquals(host, UUID(input.readLong(), input.readLong()))
                        val out = DataOutputStream(control.getOutputStream())
                        out.writeByte(DmProtocol.READY)
                        out.writeLong(session.mostSignificantBits)
                        out.writeLong(session.leastSignificantBits)
                        out.writeShort(1234)
                        assertEquals(session, ready.get(5, TimeUnit.SECONDS))
                        out.writeByte(DmProtocol.OPEN)
                        out.writeLong(42)
                        server.accept().use { data ->
                            data.soTimeout = 5000
                            val attach = DataInputStream(data.getInputStream())
                            assertEquals("DMG2", attach.readNBytes(4).decodeToString())
                            assertEquals(DmProtocol.ROLE_ATTACH, attach.readUnsignedByte())
                            assertEquals(session, UUID(attach.readLong(), attach.readLong()))
                            assertEquals(42L, attach.readLong())
                        }
                    }
                } finally {
                    tunnel.close()
                }
            }
        }
    }

    @Test
    fun guestCanReachAcceleratedGatewayOrFallBackToDirect() {
        val direct = DmEndpoint.parse("direct.test:15567").getOrThrow()
        val accelerated = ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1")).use { server ->
            val route = DmEndpoint.parse("127.0.0.1:${server.localPort}").getOrThrow()
            val gateway = CompletableFuture.runAsync {
                server.accept().use { socket ->
                    val request = socket.getInputStream().readNBytes(13)
                    assertEquals("DMG2", request.copyOfRange(0, 4).decodeToString())
                    assertEquals(4, request[4].toInt())
                    request[4] = 14
                    socket.getOutputStream().write(request, 0, 5)
                    socket.getOutputStream().write(request, 5, 8)
                }
            }
            assertEquals(route, route.reachableOr(direct))
            gateway.get(3, TimeUnit.SECONDS)
            route
        }
        assertEquals(direct, accelerated.reachableOr(direct))
    }

    @Test
    fun guestRequiresGatewayReplyEvenWhenTcpAccepts() {
        val direct = DmEndpoint.parse("direct.test:15567").getOrThrow()
        ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1")).use { server ->
            val route = DmEndpoint.parse("127.0.0.1:${server.localPort}").getOrThrow()
            val gateway = CompletableFuture.runAsync {
                repeat(4) { case ->
                    server.accept().use { socket ->
                        socket.soTimeout = 4000
                        val request = socket.getInputStream().readNBytes(13)
                        when (case) {
                            0 -> Unit // Legacy gateway closes on the unknown role.
                            1 -> socket.getOutputStream().write(request)
                            2 -> {
                                request[4] = 14
                                request[5] = (request[5].toInt() xor 1).toByte()
                                socket.getOutputStream().write(request)
                            }
                            3 -> assertEquals(-1, socket.getInputStream().read()) // Silent frontend.
                        }
                    }
                }
            }
            repeat(4) { assertEquals(direct, route.reachableOr(direct)) }
            gateway.get(4, TimeUnit.SECONDS)
        }
    }
}
