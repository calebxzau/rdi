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
    fun `V2 pins the native pack UUID and exact revision`() {
        val id = "01900000-0000-7000-8000-000000000001"
        val version = "01900000-0000-7000-8000-000000000002"
        val json = """{"modpackSource":"v2","modpackId":"$id","modpackName":"星空","packVer":"1.0","modpackVersionId":"$version","modpackRevId":2}"""
        fun parse(value: String) = DmPackContext.parse(Base64.getEncoder().encodeToString(value.toByteArray()))
        val pack = parse(json).getOrThrow()
        val host = DmHostInfo(
            UUID.fromString(id), "房间", modpackId = pack.modpackId, packVer = "展示名称已修改",
            modpackSource = "v2", modpackVersionId = UUID.fromString(version), modpackRevId = 2,
            checkpointCycleId = UUID.fromString(version), checkpointSequence = 1, checkpointManifestSha1 = "abcd".repeat(10),
        )
        pack.validateHost(host)
        kotlin.test.assertFailsWith<IllegalArgumentException> { pack.validateHost(host.copy(modpackRevId = 1)) }
        kotlin.test.assertFailsWith<IllegalArgumentException> { pack.validateHost(host.copy(modpackSource = "v1")) }
        assertTrue(parse(json.replace("v2", "v1")).isFailure)
        assertTrue(parse(json.replace(":2}", ":0}")).isFailure)
        assertTrue(parse(json.replace("modpackRevId", "unknown")).isFailure)
    }

    @Test
    fun `invalid context fails before opening a host`() {
        assertTrue(DmPackContext.parse("!!!").isFailure)
        val invalid = """{"modpackId":"1-2-3-4-5","modpackName":"星空工坊","packVer":"1.0"}"""
        assertTrue(DmPackContext.parse(Base64.getEncoder().encodeToString(invalid.toByteArray())).isFailure)
    }
}
