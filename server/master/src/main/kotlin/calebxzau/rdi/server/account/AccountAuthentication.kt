package calebxzau.rdi.server.account

import calebxzhou.rdi.master.net.response
import io.ktor.http.HttpStatusCode
import io.ktor.http.auth.HttpAuthHeader
import io.ktor.server.auth.AuthenticationConfig
import io.ktor.server.auth.AuthenticationContext
import io.ktor.server.auth.AuthenticationFailedCause
import io.ktor.server.auth.AuthenticationProvider
import io.ktor.server.auth.parseAuthorizationHeader
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.bson.types.ObjectId
import java.security.KeyFactory
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import java.time.Instant
import java.util.Base64
import java.util.HexFormat
import java.util.UUID

data class AccountPrincipal(val uuid: UUID, val legacyOid: ObjectId)

class AccountJwtVerifier(
    publicKeys: Map<String, String>,
    private val now: () -> Long = { Instant.now().epochSecond },
) {
    private val keys = publicKeys.mapValues { (kid, encoded) ->
        require(kid.isNotBlank())
        val raw = Base64.getDecoder().decode(encoded)
        require(raw.size == 32) { "Ed25519 public key must be 32 bytes" }
        val prefix = HexFormat.of().parseHex("302a300506032b6570032100")
        KeyFactory.getInstance("Ed25519").generatePublic(X509EncodedKeySpec(prefix + raw))
    }

    init {
        require(keys.isNotEmpty()) { "Configure jwt.publicKeys before starting Master" }
    }

    fun verify(token: String): AccountPrincipal? = try {
        require(token.length <= 8192)
        val parts = token.split('.', limit = 4)
        require(parts.size == 3)
        val header = parse(parts[0])
        require(header["alg"] == JsonPrimitive("EdDSA") && header["typ"] == JsonPrimitive("JWT"))
        require("crit" !in header && "b64" !in header)
        val kid = header.getValue("kid").jsonPrimitive
        require(kid.isString)
        val key = keys.getValue(kid.content)
        val signature = decode(parts[2])
        require(signature.size == 64)
        val verifier = Signature.getInstance("Ed25519")
        verifier.initVerify(key)
        verifier.update(token.substringBeforeLast('.').toByteArray(Charsets.US_ASCII))
        require(verifier.verify(signature))

        val claims = parse(parts[1])
        require(claims["iss"] == JsonPrimitive("dm-master"))
        val audiences = claims.getValue("aud").jsonArray
        require(audiences.all { it.jsonPrimitive.isString })
        require(JsonPrimitive("server-master") in audiences)
        val issued = claims.getValue("iat").jsonPrimitive
        val expires = claims.getValue("exp").jsonPrimitive
        require(!issued.isString && !expires.isString)
        val current = now()
        require(issued.long in (current - 3599)..current && expires.long == issued.long + 3600)
        val sub = claims.getValue("sub").jsonPrimitive
        val uid = claims.getValue("uid").jsonPrimitive
        require(sub.isString && uid.isString)
        val uuid = UUID.fromString(sub.content)
        val oid = ObjectId(uid.content)
        require(uuid.toString() == sub.content && oid.toHexString() == uid.content)
        AccountPrincipal(uuid, oid)
    } catch (_: Exception) {
        // Malformed or untrusted input is an authentication failure.
        null
    }

    private fun parse(part: String): JsonObject =
        Json.parseToJsonElement(decode(part).decodeToString(throwOnInvalidSequence = true)).jsonObject

    private fun decode(part: String): ByteArray {
        val decoded = Base64.getUrlDecoder().decode(part)
        require(Base64.getUrlEncoder().withoutPadding().encodeToString(decoded) == part)
        return decoded
    }
}

fun AuthenticationConfig.accountJwt(verifier: AccountJwtVerifier, matches: suspend (AccountPrincipal) -> Boolean) {
    register(AccountAuthentication(verifier, matches))
}

private class AccountAuthentication(
    private val verifier: AccountJwtVerifier,
    private val matches: suspend (AccountPrincipal) -> Boolean,
) : AuthenticationProvider(Config()) {
    private class Config : AuthenticationProvider.Config("auth-jwt")

    override suspend fun onAuthenticate(context: AuthenticationContext) {
        val header = context.call.request.parseAuthorizationHeader()
        val account = (header as? HttpAuthHeader.Single)
            ?.takeIf { it.authScheme.equals("Bearer", ignoreCase = true) }
            ?.let { verifier.verify(it.blob) }
        if (account != null && matches(account)) {
            context.principal(account)
            return
        }
        context.challenge("auth-jwt", AuthenticationFailedCause.InvalidCredentials) { challenge, call ->
            call.response<Unit>(-401, "登录凭据无效", null, HttpStatusCode.Unauthorized)
            challenge.complete()
        }
    }
}
