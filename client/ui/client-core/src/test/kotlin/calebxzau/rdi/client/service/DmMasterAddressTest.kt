package calebxzau.rdi.client.service

import kotlin.test.Test
import kotlin.test.assertEquals

class DmMasterAddressTest {
    @Test
    fun `dm-master runs on the game server host`() {
        assertEquals("https://rdi.calebxzhou.cn:15566", dmMasterUrl("https://rdi.calebxzhou.cn:65331"))
    }

    @Test
    fun `local server supplies the game DM address`() {
        assertEquals(
            listOf("-Drdi.dm.server=http://127.0.0.1:15566"),
            dmGameJvmArgs("http://127.0.0.1:65231"),
        )
    }
}
