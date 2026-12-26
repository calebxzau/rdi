package calebxzhou.rdi.mc.client.mcpimpl211

import calebxzau.mc.common2021.mcp.GameSnapshots
import calebxzhou.rdi.mc.client.compat.RJeiRuntimeStore
import calebxzhou.rdi.mc.common2.mcp.McpError
import calebxzhou.rdi.mc.common2.mcp.model.RecipeQuery
import calebxzhou.rdi.mc.common2.mcp.model.RecipeSnapshot
import calebxzhou.rdi.mc.common2.mcp.model.RecipeProcess

object RecipeProcessIndex {
    @Volatile
    private var snapshot = Snapshot.EMPTY

    fun clear() {
        snapshot = Snapshot.EMPTY
    }

    fun query(request: RecipeQuery): RecipeSnapshot {
        val runtime = RJeiRuntimeStore.runtime ?: throw McpError("jei_not_ready")
        val key = RecipeIndexKey(RJeiRuntimeStore.generation, GameSnapshots.revision(), request.includeHidden)
        val current = snapshot.takeIf { it.key == key } ?: run {
            val processes = JeiRecipeProcessCollector.collect(runtime, request.includeHidden)
            Snapshot(
                key = key,
                byOutputItem = processes
                    .flatMap { process -> process.outputs.map { it.itemId to process } }
                    .groupBy({ it.first }, { it.second }),
            ).also { snapshot = it }
        }
        val result = GameSnapshots.recipes(
            request,
            key.jeiGeneration,
            { current.byOutputItem[it].orEmpty() },
            JeiRecipeProcessCollector::recipeStack,
        )
        if (key.jeiGeneration != RJeiRuntimeStore.generation || key.revision != GameSnapshots.revision()) {
            clear()
            throw McpError("recipe snapshot changed")
        }
        return result
    }

    private data class RecipeIndexKey(val jeiGeneration: Int, val revision: Long, val includeHidden: Boolean)

    private data class Snapshot(
        val key: RecipeIndexKey? = null,
        val byOutputItem: Map<String, List<RecipeProcess>> = emptyMap(),
    ) {
        companion object {
            val EMPTY = Snapshot()
        }
    }
}
