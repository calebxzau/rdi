package calebxzhou.rdi.mc.common2.mcp.model

import kotlinx.serialization.Serializable

@Serializable
data class CommandQ(
    val command: String,
    val waitMs: Int = 1000,
) {
    companion object {
        const val MAX_WAIT_MS = 5000
    }
}

@Serializable
data class CommandResult(
    /** The command as run, without the leading slash. */
    val command: String,
    /** Chat messages shown while the command ran, oldest first; may include unrelated chat. */
    val messages: List<String>,
)
