package calebxzau.rdi.mc.client.dm

import com.google.common.net.HostAndPort
import com.google.common.net.InetAddresses
import com.google.common.net.InternetDomainName
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import org.slf4j.LoggerFactory

data class DmEndpoint private constructor(
    val host: String,
    val port: Int,
    val displayHost: String,
) {
    companion object {
        fun parse(value: String): Result<DmEndpoint> = runCatching {
            val text = value.trim()
            require(text.isNotEmpty()) { "网关地址不能为空" }
            val parsed = HostAndPort.fromString(text)
            require(parsed.hasPort()) { "网关地址必须包含端口" }
            val port = parsed.port
            require(port in 1..65535) { "网关端口必须在1到65535之间" }
            val host = parsed.host
            require(host.isNotEmpty()) { "网关主机不能为空" }
            val bracketed = text.startsWith("[")
            require(bracketed == host.contains(':')) { "IPv6网关地址必须使用方括号" }
            require(InetAddresses.isInetAddress(host) || InternetDomainName.isValid(host)) { "网关主机无效" }
            DmEndpoint(host, port, if (host.contains(':')) "[${host}]" else host)
        }
    }

    /** Called on the join worker before Minecraft takes ownership of the guest socket. */
    internal fun reachableOr(direct: DmEndpoint): DmEndpoint {
        if (this == direct) return direct
        return try {
            Socket().use { socket ->
                socket.connect(InetSocketAddress(host, port), 2000)
                DmProtocol.probe(socket, 2000)
            }
            this
        } catch (error: IOException) {
            LoggerFactory.getLogger(DmEndpoint::class.java).warn("DM加速网关探活失败，切换直连。{}", error.message)
            direct
        }
    }

    fun gameAddress(gamePort: Int): String {
        require(gamePort in 1..65535)
        return "${displayHost}:${gamePort}"
    }
}
