package calebxzau.mc.common2021.mcp

import calebxzhou.rdi.mc.common2.mcp.McpError
import net.minecraft.client.Minecraft
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

/** Skip queued writes when the IPC caller cancels or times out before the client executes them. */
internal fun <T> onGameThread(action: () -> T): T {
    val mc = Minecraft.getInstance()
    if (mc.isSameThread) return action()
    val result = CompletableFuture<T>()
    mc.execute {
        if (!result.isDone) {
            try {
                result.complete(action())
            } catch (error: Throwable) {
                result.completeExceptionally(error)
            }
        }
    }
    return try {
        result.get(10, TimeUnit.SECONDS)
    } catch (error: ExecutionException) {
        throw error.cause ?: error
    } catch (error: TimeoutException) {
        throw McpError("the game did not respond in time", error)
    } finally {
        result.cancel(false)
    }
}
