package calebxzhou.rdi.mc.common2.mcp.model

import kotlinx.serialization.Serializable

@Serializable
data class BlockRange(val discrete: List<RBlockPos>, val box: List<RBlockAABB>)
