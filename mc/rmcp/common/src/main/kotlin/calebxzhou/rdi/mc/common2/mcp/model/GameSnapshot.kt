package calebxzhou.rdi.mc.common2.mcp.model

import kotlinx.serialization.EncodeDefault
import kotlinx.serialization.Serializable

@Serializable
data class RegistrySnapshotQ(val revision: String? = null)

@Serializable
data class RegistrySnapshot(
    val revision: String,
    @EncodeDefault(EncodeDefault.Mode.NEVER)
    val entries: List<RegistryEntry>? = null,
)

@Serializable
data class RegistryEntry(val kind: String, val id: String, val name: String)

@Serializable
data class RecipeQuery(
    val items: List<String>,
    val includeHidden: Boolean = false,
    val inventory: Boolean = false,
    val revision: String? = null,
    val ingredientItemId: String? = null,
)

@Serializable
data class RecipeSnapshot(
    val revision: String,
    val recipes: List<RecipeProcess>,
    @EncodeDefault(EncodeDefault.Mode.NEVER)
    val inventory: List<RecipeStack>? = null,
    val tagInventoryMatches: Map<String, List<String>> = emptyMap(),
)
