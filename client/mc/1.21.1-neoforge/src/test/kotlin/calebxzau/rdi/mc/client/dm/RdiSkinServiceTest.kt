package calebxzau.rdi.mc.client.dm

import calebxzhou.rdi.mc.common.RDI
import java.util.Base64
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class RdiSkinServiceTest {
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
