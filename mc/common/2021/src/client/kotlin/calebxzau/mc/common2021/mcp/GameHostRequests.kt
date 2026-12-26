package calebxzau.mc.common2021.mcp

import calebxzhou.rdi.mc.common2.mcp.McpError
import calebxzhou.rdi.mc.common2.mcp.McpNoPlayerError
import calebxzhou.rdi.mc.common2.mcp.model.McpC2SNetPacket
import calebxzhou.rdi.mc.common2.mcp.model.McpS2CNetPacket
import net.minecraft.client.Minecraft
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

internal class GameHostRequests(private val transmit: (McpC2SNetPacket) -> Unit) {
    private val pending = ConcurrentHashMap<String, CompletableFuture<String>>()

    fun send(packet: McpC2SNetPacket): Result<String> = runCatching {
        val future = CompletableFuture<String>()
        pending[packet.reqId] = future
        try {
            onGameThread {
                val mc = Minecraft.getInstance()
                if (mc.player == null || mc.connection == null) throw McpNoPlayerError()
                if (!future.isDone) transmit(packet)
            }
            future.get(30, TimeUnit.SECONDS)
        } catch (error: TimeoutException) {
            throw McpError("host response timed out, outcome unknown", error)
        } catch (error: ExecutionException) {
            throw error.cause ?: error
        } finally {
            pending.remove(packet.reqId)
        }
    }

    fun complete(packet: McpS2CNetPacket) {
        pending.remove(packet.reqId)?.complete(packet.text)
    }

    fun disconnect() {
        pending.values.forEach { it.completeExceptionally(McpError("host disconnected, outcome unknown")) }
    }
}
