package calebxzhou.rdi.mc.common2.mcp.model

import kotlinx.serialization.Serializable

/**
 * calebxzhou @ 2026-05-18 13:28
 */

@Serializable
data class RecipeStack(
    val itemId: String,
    val count: Int = 1,
    val chance: Float = 1f,
    val remainder: RecipeStack? = null,
)

@Serializable
data class RecipeFluidStack(
    val fluidId: String,
    val amount: Int,
    val chance: Float = 1f,
)

@Serializable
data class RecipeItemTag(
    val tagId: String,
    val count: Int = 1,
    val candidateCount: Int = 0,
    val examples: List<RecipeStack> = emptyList(),
)

@Serializable
data class RecipeIngredient(
    val items: List<RecipeStack> = emptyList(),
    val fluids: List<RecipeFluidStack> = emptyList(),
    val tags: List<RecipeItemTag> = emptyList(),
    val count: Int = 1,
    val chance: Float = 1f,
) {
    val isEmpty get() = items.isEmpty() && fluids.isEmpty() && tags.isEmpty()
}

@Serializable
data class RecipeShape(
    val pattern: List<String>,
    val key: Map<String, RecipeIngredient>,
)

@Serializable
data class RecipeProcess(
    val recipeId: String,
    val type: String,
    val outputs: List<RecipeStack> = emptyList(),
    val fluidOutputs: List<RecipeFluidStack> = emptyList(),
    val inputs: List<RecipeIngredient> = emptyList(),
    val catalysts: List<RecipeIngredient> = emptyList(),
    val renderOnly: List<RecipeIngredient> = emptyList(),
    val shape: RecipeShape? = null,
    val special: Boolean = false,
    val experience: Float? = null,
    val cookTime: Int? = null,
)
