package calebxzau.rdi.mc.client.dm

import calebxzhou.rdi.mc.client.RMcSessionService
import calebxzhou.rdi.mc.common.RDI
import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import java.util.Base64
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

class RdiSkinServiceTest {
    @Test
    fun profileLookupRejectsAnErrorEnvelopeOrWrongIdentityAndAcceptsAnUndashedUuid() {
        val oldPlay = System.getProperty("rdi.play")
        val oldService = System.getProperty("rdi.dm.server")
        val player = UUID.fromString("01a2ce8b-d541-7345-8abc-5f23ac19105f")
        val id = player.toString().replace("-", "")
        val play = "https://legacy.example:65331\nlocalhost\nTest\n25565\n$player\nNew_1"
        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        val responses = ArrayDeque(listOf(
            """{"code":-1,"msg":"route not found"}""",
            """{"id":"66a00000000000000000000100000000","name":"Old_1","properties":[]}""",
            """{"id":"$id","name":"New_1"}""",
            """{"id":"$id","name":"New_1","properties":[]}""",
        ))
        server.createContext("/session/minecraft/profile/$id") { exchange ->
            exchange.use {
                val body = responses.removeFirst().toByteArray()
                it.responseHeaders.add("Content-Type", "application/json")
                it.sendResponseHeaders(200, body.size.toLong())
                it.responseBody.write(body)
            }
        }
        try {
            server.start()
            System.setProperty("rdi.play", Base64.getEncoder().encodeToString(play.toByteArray()))
            System.setProperty("rdi.dm.server", "http://127.0.0.1:${server.address.port}")
            val service = RMcSessionService()
            repeat(3) { assertNull(service.fetchProfile(player, false)) }
            assertEquals(player, service.fetchProfile(player, false)?.profile()?.id)
        } finally {
            server.stop(0)
            if (oldPlay == null) System.clearProperty("rdi.play") else System.setProperty("rdi.play", oldPlay)
            if (oldService == null) System.clearProperty("rdi.dm.server") else System.setProperty("rdi.dm.server", oldService)
        }
    }

    @Test
    fun profileAndClothesUseTheAccountOriginWithoutChangingTheLegacyHost() {
        val oldPlay = System.getProperty("rdi.play")
        val oldService = System.getProperty("rdi.dm.server")
        val player = UUID.fromString("01a2ce8b-d541-7345-8abc-5f23ac19105f")
        val play = "https://legacy.example:65331\nlocalhost\nTest\n25565\n$player\nNew_1"
        try {
            System.setProperty("rdi.play", Base64.getEncoder().encodeToString(play.toByteArray()))
            System.setProperty("rdi.dm.server", "https://accounts.example:15566/")
            assertEquals("https://accounts.example:15566", RDI.getAccountServiceUrl())
            assertEquals("https://accounts.example:15566/mc-profile/$player/clothes?authlibVer=4",
                RDI.getTextureQueryUrl(player, "4"))
            assertEquals("https://legacy.example:65331", RDI.IHQ_URL)
            System.setProperty("rdi.dm.server", "http://127.0.0.1:15566")
            assertEquals("http://127.0.0.1:15566", RDI.getAccountServiceUrl())
            for (invalid in listOf("", "http://remote.example", "https://user@accounts.example/", "https://accounts.example/?q")) {
                System.setProperty("rdi.dm.server", invalid)
                assertFailsWith<IllegalArgumentException> { RDI.getTextureQueryUrl(player, "4") }
            }
        } finally {
            if (oldPlay == null) System.clearProperty("rdi.play") else System.setProperty("rdi.play", oldPlay)
            if (oldService == null) System.clearProperty("rdi.dm.server") else System.setProperty("rdi.dm.server", oldService)
        }
    }
}
