package calebxzhou.rdi.mc.common2.mcp.model

import kotlinx.serialization.Serializable

@Serializable
data class ModInfoQ(
    val id: String,
)

@Serializable
data class ModInfo(
    val id: String,
    val name: String,
    val version: String,
    val description: String,
    val dependencies: List<ModDependency>,
)

@Serializable
data class ModDependency(
    val id: String,
    val versionRange: String,
    val type: String,
    val ordering: String,
    val side: String,
)
