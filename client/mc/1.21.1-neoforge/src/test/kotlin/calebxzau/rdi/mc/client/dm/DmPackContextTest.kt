package calebxzau.rdi.mc.client.dm

import java.util.Base64
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class DmPackContextTest {
    @Test
    fun `launcher context preserves Chinese names and version`() {
        val id = "67548199-694f-647a-6535-000100000000"
        val json = """{"modpackId":"$id","modpackName":"星空工坊整合包","packVer":"1.0"}"""
        val encoded = Base64.getEncoder().encodeToString(json.toByteArray(Charsets.UTF_8))
        val pack = DmPackContext.parse(encoded).getOrThrow()
        assertEquals(DmPackContext(UUID.fromString(id), "星空工坊整合包", "1.0"), pack)
        assertEquals("小明的星空工坊", DmPackContext.defaultHostName("小明", pack.modpackName))
        assertEquals("小明的世界", DmPackContext.defaultHostName("小明", "  "))
    }

    @Test
    fun `invalid context fails before opening a host`() {
        assertTrue(DmPackContext.parse("!!!").isFailure)
        val invalid = """{"modpackId":"1-2-3-4-5","modpackName":"星空工坊","packVer":"1.0"}"""
        assertTrue(DmPackContext.parse(Base64.getEncoder().encodeToString(invalid.toByteArray())).isFailure)
    }
}
