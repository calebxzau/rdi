package calebxzau.rdi.mc.client.dm

import net.minecraft.client.multiplayer.ServerData
import net.minecraft.network.FriendlyByteBuf

/** The socket uses the tunnel port. Only the login packets use the room's logical route and ticket. */
object DmLoginWire20 {
    @JvmStatic
    fun routePort(data: ServerData?, defaultPort: Int): Int =
        (data as? DmServerData)?.routePort ?: defaultPort

    @JvmStatic
    fun writeTicket(buffer: FriendlyByteBuf, ticket: String?) {
        if (ticket != null) buffer.writeUtf(ticket, DmJoinTicketVerifier.MAX_TICKET_CHARS)
    }

    @JvmStatic
    fun readTicket(buffer: FriendlyByteBuf): String? =
        if (buffer.isReadable) buffer.readUtf(DmJoinTicketVerifier.MAX_TICKET_CHARS) else null
}
