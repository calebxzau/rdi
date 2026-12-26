package calebxzhou.rdi.mc.client.compat

import calebxzhou.rdi.mc.client.mcpimpl211.RecipeProcessIndex
import mezz.jei.api.IModPlugin
import mezz.jei.api.JeiPlugin
import mezz.jei.api.runtime.IJeiRuntime
import net.minecraft.resources.ResourceLocation

/**
 * calebxzhou @ 2026-05-22 20:28
 */
@JeiPlugin
class RJeiPlugin : IModPlugin {
    override fun getPluginUid(): ResourceLocation {
        return UID
    }

    override fun onRuntimeAvailable(jeiRuntime: IJeiRuntime) {
        RJeiRuntimeStore.set(jeiRuntime)
    }

    override fun onRuntimeUnavailable() {
        RJeiRuntimeStore.clear()
    }

    companion object {
        private val UID: ResourceLocation = ResourceLocation.fromNamespaceAndPath("rdi", "jei_plugin")
    }
}

object RJeiRuntimeStore {
    @Volatile
    private var state = State()

    val runtime: IJeiRuntime? get() = state.runtime

    val generation: Int get() = state.generation

    fun set(runtime: IJeiRuntime) {
        state = State(runtime, state.generation + 1)
    }

    fun clear() {
        state = State(generation = state.generation + 1)
        RecipeProcessIndex.clear()
    }

    private data class State(
        val runtime: IJeiRuntime? = null,
        val generation: Int = 0,
    )
}
