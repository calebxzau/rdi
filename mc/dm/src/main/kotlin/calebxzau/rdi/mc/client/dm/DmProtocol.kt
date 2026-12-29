package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.InputStream
import java.io.IOException
import java.io.OutputStream
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.util.UUID
import java.util.concurrent.ThreadLocalRandom
import java.util.concurrent.TimeUnit

object DmProtocol {
    private val PREFACE = byteArrayOf('D'.code.toByte(), 'M'.code.toByte(), 'G'.code.toByte(), '2'.code.toByte())
    const val ROLE_CONTROL: Int = 1
    const val ROLE_ATTACH: Int = 2
    const val ROLE_CONTROL_CLAIM: Int = 3
    const val ROLE_PROBE: Int = 4
    const val PROBE_REPLY: Int = 14
    const val READY: Int = 1
    const val BUSY: Int = 2
    const val NO_PORT: Int = 3
    const val OPEN: Int = 4
    const val FAILED: Int = 5
    const val PING: Int = 6
    const val PONG: Int = 7
    const val HOST_NOT_FOUND: Int = 8
    const val MASTER_UNAVAILABLE: Int = 9
    const val CLAIM_REFUSED: Int = 10
    const val TICKET_REFUSED: Int = 11
    const val VERSION_OUTDATED = 13
    const val NOT_OWNER: Int = 12

    /** The reply must come from a DMG2 gateway, even when a TCP forwarder accepts connections by itself. */
    internal fun probe(socket: Socket, timeoutMillis: Int) {
        val request = ByteBuffer.allocate(13)
            .put(PREFACE).put(ROLE_PROBE.toByte()).putLong(ThreadLocalRandom.current().nextLong()).array()
        socket.getOutputStream().write(request)
        val response = ByteArray(request.size)
        val input = socket.getInputStream()
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMillis.toLong())
        var offset = 0
        while (offset < response.size) {
            val remaining = deadline - System.nanoTime()
            if (remaining <= 0) throw SocketTimeoutException("DM网关探活超时")
            socket.soTimeout = TimeUnit.NANOSECONDS.toMillis(remaining).toInt().coerceAtLeast(1)
            val count = input.read(response, offset, response.size - offset)
            if (count < 0) throw IOException("DM网关探活响应不完整")
            offset += count
        }
        request[PREFACE.size] = PROBE_REPLY.toByte()
        if (!response.contentEquals(request)) throw IOException("DM网关探活响应无效")
    }

    /** [ticket] proves who is registering; [claimId] is the takeover claim this player was elected with, if any. */
    internal fun writeRegister(output: OutputStream, hostId: UUID, ticket: String, base: Version, claimId: UUID? = null) {
        val data = DataOutputStream(output)
        data.write(PREFACE)
        data.writeByte(if (claimId == null) ROLE_CONTROL else ROLE_CONTROL_CLAIM)
        data.writeLong(hostId.mostSignificantBits)
        data.writeLong(hostId.leastSignificantBits)
        if (claimId != null) {
            data.writeLong(claimId.mostSignificantBits)
            data.writeLong(claimId.leastSignificantBits)
        }
        val ticketBytes = ticket.toByteArray(Charsets.US_ASCII)
        require(ticketBytes.size in 1..2048) { "DM票据长度无效" }
        data.writeShort(ticketBytes.size)
        data.write(ticketBytes)
        data.version(base)
        data.flush()
    }

    fun readRegistrationReply(input: InputStream): RegistrationReply {
        val data = DataInputStream(input)
        return when (data.readUnsignedByte()) {
            READY -> {
                val session = UUID(data.readLong(), data.readLong())
                val port = data.readUnsignedShort()
                require(port != 0) { "DM网关返回了无效游戏端口" }
                RegistrationReply.Ready(session, port)
            }
            BUSY -> RegistrationReply.Busy
            NO_PORT -> RegistrationReply.NoPort
            HOST_NOT_FOUND -> RegistrationReply.HostNotFound
            MASTER_UNAVAILABLE -> RegistrationReply.MasterUnavailable
            CLAIM_REFUSED -> RegistrationReply.ClaimRefused
            TICKET_REFUSED -> RegistrationReply.TicketRefused
            VERSION_OUTDATED -> RegistrationReply.VersionOutdated
            NOT_OWNER -> RegistrationReply.NotOwner
            else -> error("未知DM网关注册响应")
        }
    }

    fun readControlMessage(input: DataInputStream): ControlMessage {
        return when (input.readUnsignedByte()) {
            OPEN -> ControlMessage.Open(input.readLong())
            PING -> ControlMessage.Ping
            else -> error("未知DM网关控制消息")
        }
    }

    fun writePong(output: OutputStream) {
        val data = DataOutputStream(output)
        data.writeByte(PONG)
        data.flush()
    }

    fun writeFailed(output: OutputStream, connection: Long) {
        val data = DataOutputStream(output)
        data.writeByte(FAILED)
        data.writeLong(connection)
        data.flush()
    }

    fun writeAttach(output: OutputStream, session: UUID, connection: Long) {
        val data = DataOutputStream(output)
        data.write(PREFACE)
        data.writeByte(ROLE_ATTACH)
        data.writeLong(session.mostSignificantBits)
        data.writeLong(session.leastSignificantBits)
        data.writeLong(connection)
        data.flush()
    }

    sealed interface RegistrationReply {
        data class Ready(val session: UUID, val gamePort: Int) : RegistrationReply
        data object Busy : RegistrationReply
        data object NoPort : RegistrationReply
        data object HostNotFound : RegistrationReply
        data object MasterUnavailable : RegistrationReply
        data object ClaimRefused : RegistrationReply
        data object TicketRefused : RegistrationReply
        data object VersionOutdated : RegistrationReply
        data object NotOwner : RegistrationReply
    }

    sealed interface ControlMessage {
        data class Open(val connection: Long) : ControlMessage
        data object Ping : ControlMessage
    }
}
