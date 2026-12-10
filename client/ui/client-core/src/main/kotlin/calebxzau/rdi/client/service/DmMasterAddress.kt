package calebxzau.rdi.client.service

import java.net.URI

private const val DM_MASTER_PORT = 15566

fun dmMasterUrl(serverBase: String): String {
    val server = URI(serverBase)
    return URI(server.scheme, null, requireNotNull(server.host), DM_MASTER_PORT, null, null, null).toString()
}

fun dmGameJvmArgs(serverBase: String): List<String> = listOf("-Drdi.dm.server=${dmMasterUrl(serverBase)}")
