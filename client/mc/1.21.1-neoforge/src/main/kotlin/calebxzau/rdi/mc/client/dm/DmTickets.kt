package calebxzau.rdi.mc.client.dm

import calebxzhou.rdi.mc.common.RDI
import calebxzau.rdi.mc.ipc.GameIpc
import com.google.gson.JsonObject
import com.google.gson.JsonParser
import com.google.gson.JsonPrimitive
import net.minecraft.client.Minecraft
import org.slf4j.LoggerFactory
import java.io.IOException
import java.net.URI
import java.util.Base64
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeoutException

/** What a ticket may be used for; the RDI master signs this into the ticket. */
enum class DmTicketAudience(val wireName: String) {
    Api("api"),
    Tunnel("tunnel"),
    Join("join"),
}

/** The launcher could not renew the login bound to this game. */
class DmLoginExpiredException : IllegalStateException("登录已过期，请在RDI启动器重新登录并重启游戏")

private class DmTicketIpcException(message: String, cause: Throwable) : IllegalStateException(message, cause)

/** Short-lived proof of who this player is. Tickets go to DM services and hosts; the account token never does. */
interface DmTicketSource {
    fun apiTicket(): Result<String>
    fun invalidateApiTicket()
    fun tunnelTicket(room: UUID): Result<String>
    fun joinTicket(room: UUID): Result<String>
}

/**
 * Keeps one API ticket and replaces it halfway through its 30 minutes, so that a player who gets
 * disconnected while the RDI master is away still holds a ticket for the takeover. Age is measured
 * on this machine's monotonic clock, so a wrong system clock does not matter.
 */
class DmTicketClient(
    private val fetch: (DmTicketAudience, UUID?) -> Result<String>,
    private val nanoTime: () -> Long = System::nanoTime,
) : DmTicketSource {
    private class Cached(val ticket: String, val fetchedAt: Long)

    private var cached: Cached? = null

    override fun apiTicket(): Result<String> = synchronized(this) {
        val current = cached
        if (current != null && nanoTime() - current.fetchedAt < API_REFRESH_NANOS) {
            return@synchronized Result.success(current.ticket)
        }
        fetch(DmTicketAudience.Api, null).map { ticket ->
            cached = Cached(ticket, nanoTime())
            ticket
        }.recoverCatching { error ->
            // Still valid for a while, and the RDI master may be back before it runs out.
            if (current != null && error !is DmLoginExpiredException && error !is DmTicketIpcException &&
                error !is IllegalArgumentException &&
                nanoTime() - current.fetchedAt < API_USABLE_NANOS) {
                logger.warn("Cannot refresh the DM ticket; keeping the current one", error)
                current.ticket
            } else {
                cached = null
                throw error
            }
        }
    }

    override fun invalidateApiTicket() {
        synchronized(this) { cached = null }
    }

    override fun tunnelTicket(room: UUID): Result<String> = fetch(DmTicketAudience.Tunnel, room)

    override fun joinTicket(room: UUID): Result<String> = fetch(DmTicketAudience.Join, room)

    private companion object {
        val logger = LoggerFactory.getLogger("rdi-dm-tickets")
        const val API_REFRESH_NANOS = 15L * 60 * 1_000_000_000
        // A little under the ticket's 30 minutes, for the time the request took.
        const val API_USABLE_NANOS = 29L * 60 * 1_000_000_000
    }
}

/** Request tickets over the launcher's authenticated process connection, even before dm.attach. */
object DmTickets : DmTicketSource by DmTicketClient(::fetchTicket)

internal fun parseTicketResponse(body: String): Result<String> = runCatching {
    val reply = JsonParser.parseString(body).asJsonObject
    if (reply.keySet() == setOf("loginExpired") && reply["loginExpired"].asJsonPrimitive.isBoolean &&
        reply["loginExpired"].asBoolean) throw DmLoginExpiredException()
    require(reply.keySet() == setOf("ticket")) { "启动器返回的DM票据响应无效" }
    val ticket = reply["ticket"].asJsonPrimitive
    require(ticket.isString && ticket.asString.isNotBlank()) { "启动器没有返回DM票据" }
    ticket.asString
}.recoverCatching { error ->
    if (error is DmLoginExpiredException) throw error
    throw IllegalArgumentException("启动器返回的DM票据响应无效", error)
}

/** Bind a ticket to this launch before sending it. The receiving service verifies the signature. */
internal fun validateTicket(ticket: String, account: UUID, audience: DmTicketAudience, room: UUID?) {
    val parts = ticket.split('.')
    require(ticket.length <= DmJoinTicketVerifier.MAX_TICKET_CHARS && parts.size == 2 &&
        parts.all { it.isNotEmpty() }) { "DM票据格式无效" }
    val claims = runCatching {
        JsonParser.parseString(Base64.getUrlDecoder().decode(parts[0]).decodeToString()).asJsonObject
    }.getOrElse { throw IllegalArgumentException("DM票据格式无效", it) }
    val version = claims["v"]?.takeIf { it.isJsonPrimitive }?.asJsonPrimitive
    val target = claims["room"]?.takeUnless { it.isJsonNull }
    require(version?.isNumber == true && version.asString == "1" && claims["aud"] == JsonPrimitive(audience.wireName) &&
        target == room?.let { JsonPrimitive(it.toString()) }) { "DM票据用途或房间不符" }
    require(claims["sub"] == JsonPrimitive(account.toString())) { "DM票据与启动账号不符" }
}

private fun fetchTicket(audience: DmTicketAudience, room: UUID?): Result<String> = runCatching {
    val account = Minecraft.getInstance().user.profileId
    require(account == RDI.PLAYER_ID) { "当前玩家与启动账号不符" }
    val config = requireNotNull(DmConfig.fromSystemProperty().getOrThrow()) { "未配置DM服务地址" }
    DmIpc.network.validateTransport(config)
    requestTicket(account, config.baseUri, audience, room, GameIpc::callDm).getOrThrow()
}

internal fun requestTicket(
    account: UUID,
    origin: URI,
    audience: DmTicketAudience,
    room: UUID?,
    call: (String, String) -> CompletableFuture<String>,
): Result<String> = runCatching {
    require((audience == DmTicketAudience.Api) == (room == null)) { "DM票据用途或房间不符" }
    val request = JsonObject().apply {
        addProperty("accountId", account.toString())
        addProperty("origin", origin.toString())
        addProperty("aud", audience.wireName)
        addProperty("hostId", room?.toString())
    }
    val response = try {
        call("dm.ticket", request.toString()).get()
    } catch (error: InterruptedException) {
        Thread.currentThread().interrupt()
        throw DmTicketIpcException("DM取票已中断", error)
    } catch (error: ExecutionException) {
        when (val cause = error.cause) {
            is TimeoutException -> throw DmTicketIpcException("等待启动器返回DM票据超时，请重试", cause)
            is IOException -> throw DmTicketIpcException("启动器通信失败，无法获取DM票据：${cause.message}", cause)
            else -> throw cause ?: error
        }
    }
    val ticket = parseTicketResponse(response).getOrThrow()
    validateTicket(ticket, account, audience, room)
    ticket
}
