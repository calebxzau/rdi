package calebxzau.rdi.server.account

import calebxzhou.rdi.master.net.accountUuid
import calebxzhou.rdi.master.net.uid
import io.ktor.client.request.bearerAuth
import io.ktor.client.request.get
import io.ktor.client.statement.bodyAsText
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.install
import io.ktor.server.auth.Authentication
import io.ktor.server.auth.authenticate
import io.ktor.server.response.respondText
import io.ktor.server.routing.get
import io.ktor.server.routing.routing
import io.ktor.server.testing.testApplication
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.bson.types.ObjectId
import java.io.File
import java.security.KeyPairGenerator
import java.security.Signature
import java.util.Base64
import java.util.UUID
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

internal object TestAccountJwt {
    val uuid = UUID.fromString("01a2ce8b-d541-7345-8abc-5f23ac19105f")
    val oid = ObjectId("6b36ec80c0804a2bd5000001")
    private val fixture = Json.parseToJsonElement(File(System.getProperty("rdi.account.fixture")).readText()).jsonObject
    val token = fixture.getValue("token").jsonPrimitive.content
    private val keys = KeyPairGenerator.getInstance("Ed25519").generateKeyPair()
    private val trusted = mapOf(
        "test-1" to fixture.getValue("publicKey").jsonPrimitive.content,
        "test-2" to Base64.getEncoder().encodeToString(keys.public.encoded.takeLast(32).toByteArray()),
    )
    fun verifier(now: Long = 1798761600) = AccountJwtVerifier(trusted) { now }

    fun issue(
        id: ObjectId = oid,
        sub: UUID = uuid,
        header: String = """{"alg":"EdDSA","typ":"JWT","kid":"test-2"}""",
        claims: String = """{"iss":"dm-master","aud":["dm-master","server-master"],"sub":"$sub","uid":"$id","iat":1798761600,"exp":1798765200}""",
    ): String {
        val encoder = Base64.getUrlEncoder().withoutPadding()
        val message = encoder.encodeToString(header.toByteArray()) + "." + encoder.encodeToString(claims.toByteArray())
        val signature = Signature.getInstance("Ed25519")
        signature.initSign(keys.private)
        signature.update(message.toByteArray())
        return message + "." + encoder.encodeToString(signature.sign())
    }
}

class AccountAuthenticationTest {
    private val principal = AccountPrincipal(TestAccountJwt.uuid, TestAccountJwt.oid)

    @Test
    fun `Rust token and rotated key verify only within their lifetime`() {
        val token = TestAccountJwt.token
        assertEquals(principal, TestAccountJwt.verifier().verify(token))
        assertEquals(principal, TestAccountJwt.verifier(1798765199).verify(token))
        assertNull(TestAccountJwt.verifier(1798765200).verify(token))
        assertNull(TestAccountJwt.verifier(1798761599).verify(token))
        assertEquals(principal, TestAccountJwt.verifier().verify(TestAccountJwt.issue()))
        assertFailsWith<IllegalArgumentException> { AccountJwtVerifier(emptyMap()) }
        assertFailsWith<IllegalArgumentException> { AccountJwtVerifier(mapOf("test-1" to "AQID")) }
    }

    @Test
    fun `wrong purpose algorithm key and malformed claims fail`() {
        val verifier = TestAccountJwt.verifier()
        val header = """{"alg":"EdDSA","typ":"JWT","kid":"test-2"}"""
        val claims = """{"iss":"dm-master","aud":["dm-master","server-master"],"sub":"${principal.uuid}","uid":"${principal.legacyOid}","iat":1798761600,"exp":1798765200}"""
        for (invalid in listOf(
            header.replace("EdDSA", "HS256"),
            header.replace("JWT", "dm-ticket"),
            header.replace("test-2", "unknown"),
            header.replace("test-2", "test-1"),
        )) {
            assertNull(verifier.verify(TestAccountJwt.issue(header = invalid)))
        }
        for (invalid in listOf(
            claims.replace("dm-master", "other"),
            claims.replace("server-master", "other"),
            claims.replace("1798765200", "1798765201"),
            claims.replace("1798761600", "\"1798761600\""),
            claims.replace(principal.uuid.toString(), "1-2-3-4-5"),
            claims.replace(principal.legacyOid.toString(), "invalid"),
        )) {
            assertNull(verifier.verify(TestAccountJwt.issue(claims = invalid)))
        }
        val encoder = Base64.getUrlEncoder().withoutPadding()
        val oldHeader = encoder.encodeToString("""{"alg":"HS256","typ":"JWT"}""".toByteArray())
        val oldClaims = encoder.encodeToString("""{"iss":"rdi","uid":"${principal.legacyOid}"}""".toByteArray())
        val legacy = "$oldHeader.$oldClaims"
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec("test-only".toByteArray(), "HmacSHA256"))
        assertNull(verifier.verify("$legacy.${encoder.encodeToString(mac.doFinal(legacy.toByteArray()))}"))
        assertNull(verifier.verify(TestAccountJwt.token + "="))
        assertNull(verifier.verify(TestAccountJwt.token.dropLast(2) + "AA"))
        assertNull(verifier.verify("abc"))
    }

    @Test
    fun `Ktor requires the stored pair and ignores request identities`() = testApplication {
        application {
            install(Authentication) { accountJwt(TestAccountJwt.verifier()) { it == principal } }
            routing {
                authenticate("auth-jwt") {
                    get("/identity") { call.respondText("${call.uid}/${call.accountUuid}") }
                }
            }
        }
        val response = client.get("/identity?uid=000000000000000000000000") { bearerAuth(TestAccountJwt.token) }
        assertEquals("${principal.legacyOid}/${principal.uuid}", response.bodyAsText())
        val wrongPair = TestAccountJwt.issue(ObjectId())
        assertEquals(HttpStatusCode.Unauthorized, client.get("/identity") { bearerAuth(wrongPair) }.status)
        assertEquals(HttpStatusCode.Unauthorized, client.get("/identity").status)
    }
}
