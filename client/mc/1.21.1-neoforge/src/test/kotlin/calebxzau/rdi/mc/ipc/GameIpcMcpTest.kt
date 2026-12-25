package calebxzau.rdi.mc.ipc

import calebxzhou.rdi.mc.client.mcp.standard.StandardMcpProtocol
import calebxzhou.rdi.mc.client.mcpimpl211.McpGameImpl
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class GameIpcMcpTest {
    @Test
    fun `direct calls preserve JSON-RPC IDs and errors`() {
        val success = StandardMcpProtocol.handleJsonRpc(
            """{"jsonrpc":"2.0","id":"游戏","method":"ping"}""", McpGameImpl
        )
        val response = Json.parseToJsonElement(checkNotNull(success)).jsonObject
        assertEquals("游戏", response.getValue("id").jsonPrimitive.content)
        assertEquals("{}", response.getValue("result").toString())
        val failure = StandardMcpProtocol.handleJsonRpc(
            """{"jsonrpc":"2.0","id":9,"method":"unknown"}""", McpGameImpl
        )
        val error = Json.parseToJsonElement(checkNotNull(failure)).jsonObject
        assertEquals("9", error.getValue("id").jsonPrimitive.content)
        assertEquals("-32601", error.getValue("error").jsonObject.getValue("code").jsonPrimitive.content)
        assertNull(StandardMcpProtocol.handleJsonRpc(
            """{"jsonrpc":"2.0","method":"notifications/initialized"}""", McpGameImpl
        ))
    }
}
