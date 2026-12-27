package calebxzau.rdi.mc.client.dm

import java.net.URI
import java.util.Base64
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class DmNetworkTest {
    private val service = DmNetwork.select("service", writer = true, tunnel = true, prefetch = false)
    private val origin = URI("https://primary.example:15566/")
    private val issuer = URI("https://backup.example:65331")
    private val routed = DmConfig.fromSystemProperty(
        origin.toString(), null, "https://accelerated.example", "gateway.example:32847",
    ).getOrThrow()!!

    @Test
    fun serviceRequiresTheCompleteLauncherMode() {
        assertEquals(DmNetwork.Service, service)
        assertEquals(DmNetwork.Kotlin, DmNetwork.select(null, false, false, false))
        assertEquals(DmNetwork.Local, DmNetwork.select(null, true, true, false))
        assertEquals(DmNetwork.Local, DmNetwork.select(null, true, false, false))
        assertEquals(DmNetwork.Local, DmNetwork.select(null, false, false, true))
        assertFailsWith<IllegalArgumentException> { DmNetwork.select("service", false, false, false) }
        assertFailsWith<IllegalArgumentException> { DmNetwork.select("service", true, false, false) }
        assertFailsWith<IllegalArgumentException> { DmNetwork.select("service", true, true, true) }
        assertFailsWith<IllegalArgumentException> { DmNetwork.select("other", true, true, false) }
    }

    @Test
    fun launcherOnlyCoresRequireBothWriterAndTunnel() {
        fun select(mode: String? = null, writer: Boolean = false, tunnel: Boolean = false, prefetch: Boolean = false) =
            DmNetwork.select(mode, writer, tunnel, prefetch, requiresLauncher = true)
        assertFailsWith<IllegalArgumentException> { select() }
        assertFailsWith<IllegalArgumentException> { select(prefetch = true) }
        assertFailsWith<IllegalArgumentException> { select(writer = true) }
        assertEquals(DmNetwork.Local, select(writer = true, tunnel = true))
        assertEquals(DmNetwork.Service, select("service", writer = true, tunnel = true))
    }

    @Test
    fun serviceAllowsDifferentHttpsNodesButRejectsUnsafeOrigins() {
        service.validate(routed, issuer)
        service.validate(DmConfig(origin), issuer)
        for (prefix in listOf("https://backup.example/api", "https://backup.example/api/")) {
            service.validate(routed, URI(prefix))
        }
        assertFailsWith<IllegalArgumentException> { service.validate(DmConfig(origin.resolve("other")), issuer) }
        assertFailsWith<IllegalArgumentException> { service.validate(routed.copy(master = origin.resolve("other")), issuer) }
        for (invalid in listOf(
            "http://primary.example/", "http://127.0.0.1/", "https://user@primary.example/",
            "https://primary.example/?q", "https://primary.example/#f",
            "https://primary.example:0/", "https://primary.example:65536/",
        )) {
            val uri = URI(invalid)
            assertFailsWith<IllegalArgumentException> { service.validate(DmConfig(uri), issuer) }
            assertFailsWith<IllegalArgumentException> { service.validate(routed, uri) }
            assertFailsWith<IllegalArgumentException> { service.validate(routed.copy(master = uri), issuer) }
        }
        assertFailsWith<IllegalArgumentException> { DmHttpClient(DmConfig(URI("http://primary.example/"))) }
    }

    @Test
    fun localWriterStillUsesOnlyNumericLoopbackAndDirectGateway() {
        val local = DmConfig(URI("http://127.0.0.1:15566/"))
        val signer = URI("http://[::1]:65331")
        DmNetwork.Local.validate(local, signer)
        assertFailsWith<IllegalArgumentException> { DmNetwork.Local.validate(local, issuer) }
        assertFailsWith<IllegalArgumentException> { DmNetwork.Local.validate(routed, signer) }
        assertFailsWith<IllegalArgumentException> { DmNetwork.Local.validate(local.copy(gateway = routed.gateway), signer) }
        assertFailsWith<IllegalArgumentException> { DmNetwork.Local.validate(local, URI("http://localhost/")) }
        val info = DmGatewayInfo("gateway.example", 15567, 3)
        assertFailsWith<IllegalArgumentException> { DmNetwork.Local.endpoint(info, local) }
        assertEquals("::1", DmNetwork.Local.endpoint(info.copy(publicHost = "::1"), local).host)
    }

    @Test
    fun serviceUsesCanonicalDirectGatewayAndRequiresV3() {
        val info = DmGatewayInfo(null, 15567, 3)
        assertEquals("primary.example:25565", service.endpoint(info, routed).gameAddress(25565))
        assertEquals("direct.example", service.endpoint(info.copy(publicHost = "direct.example"), routed).host)
        assertFailsWith<IllegalArgumentException> { service.endpoint(info.copy(worldCheckpointApiVersion = 2), routed) }
        assertFailsWith<IllegalArgumentException> { service.endpoint(info.copy(worldCheckpointApiVersion = null), routed) }
        assertFailsWith<IllegalArgumentException> { service.endpoint(info.copy(publicHost = "user@direct.example"), routed) }
    }

    @Test
    fun serviceRequiresMatchingPackAndCompleteCheckpoint() {
        val pack = DmPackContext(UUID.fromString("01900000-0000-7000-8000-000000000000"), "测试", "1")
        val host = DmHostInfo(
            newCycle(), "房间", modpackId = pack.modpackId, packVer = pack.packVer,
            checkpointCycleId = newCycle(), checkpointSequence = 1, checkpointManifestSha1 = "abcd".repeat(10),
        )
        pack.validateHost(host)
        assertFailsWith<IllegalArgumentException> { pack.validateHost(host.copy(modpackId = newCycle())) }
        assertFailsWith<IllegalArgumentException> { pack.validateHost(host.copy(packVer = "2")) }
        assertFailsWith<IllegalArgumentException> { pack.validateHost(host.copy(checkpointSequence = 0)) }
        assertFailsWith<IllegalArgumentException> { pack.validateHost(host.copy(checkpointManifestSha1 = "ab")) }
    }

    @Test
    fun serviceTicketsMustBelongToThisAccountAndPurpose() {
        val account = newCycle()
        val room = newCycle()
        fun ticket(claims: String) = Base64.getUrlEncoder().withoutPadding().encodeToString(claims.toByteArray()) + ".sig"
        val api = ticket("""{"v":1,"aud":"api","sub":"$account"}""")
        val join = ticket("""{"v":1,"aud":"join","sub":"$account","room":"$room"}""")
        validateTicket(api, account, DmTicketAudience.Api, null)
        validateTicket(join, account, DmTicketAudience.Join, room)
        assertFailsWith<IllegalArgumentException> { validateTicket(api, newCycle(), DmTicketAudience.Api, null) }
        assertFailsWith<IllegalArgumentException> { validateTicket(join, account, DmTicketAudience.Join, newCycle()) }
        assertFailsWith<IllegalArgumentException> { validateTicket(join, account, DmTicketAudience.Tunnel, room) }
        assertFailsWith<IllegalArgumentException> { validateTicket(api, account, DmTicketAudience.Join, room) }
    }
}
