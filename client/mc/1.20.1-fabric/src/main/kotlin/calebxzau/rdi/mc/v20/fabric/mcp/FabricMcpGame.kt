package calebxzau.rdi.mc.v20.fabric.mcp

import calebxzau.rdi.mc.v20.client.mcp.McpGame20
import calebxzhou.rdi.mc.client.mcp.McpGameInterface

internal object FabricMcpGame : McpGame20() {
    override val operations = McpGameInterface.localOperations
}
