package calebxzau.mc.common2021.mcp

import calebxzhou.rdi.mc.common2.mcp.McpError
import calebxzhou.rdi.mc.common2.mcp.McpNoPlayerError
import calebxzhou.rdi.mc.common2.mcp.model.*
import net.minecraft.client.Minecraft
import net.minecraft.client.multiplayer.ClientLevel
import net.minecraft.core.registries.BuiltInRegistries
import net.minecraft.core.registries.Registries
import net.minecraft.locale.Language
import net.minecraft.resources.ResourceLocation
import net.minecraft.tags.TagKey
import net.minecraft.world.item.ItemStack
import java.lang.ref.WeakReference
import java.util.concurrent.atomic.AtomicLong

/** The game thread captures a consistent view. The launcher owns the search index and recipe tree. */
internal object GameSnapshots {
    private val generation = AtomicLong()
    private var level = WeakReference<ClientLevel>(null)

    fun invalidate() {
        generation.incrementAndGet()
    }

    fun revision(): Long {
        val current = Minecraft.getInstance().level
        if (level.get() !== current) {
            level = WeakReference(current)
            invalidate()
        }
        return generation.get()
    }

    fun registry(query: RegistrySnapshotQ): RegistrySnapshot {
        val revision = revision().toString()
        if (query.revision == revision) return RegistrySnapshot(revision)
        val language = Language.getInstance()
        val entries = buildList {
            BuiltInRegistries.BLOCK.forEach { block ->
                val id = BuiltInRegistries.BLOCK.getKey(block)
                add(RegistryEntry("block", id.toString(), language.name(block.descriptionId, id.path)))
            }
            BuiltInRegistries.ITEM.forEach { item ->
                val id = BuiltInRegistries.ITEM.getKey(item)
                if (id.toString() != "minecraft:air") {
                    val key = item.getDescriptionId(ItemStack(item))
                    add(RegistryEntry("item", id.toString(), language.name(key, id.path)))
                }
            }
            BuiltInRegistries.BLOCK.tagNames.forEach { tag ->
                val id = tag.location()
                add(RegistryEntry("block_tag", id.toString(), id.path))
            }
            BuiltInRegistries.ITEM.tagNames.forEach { tag ->
                val id = tag.location()
                add(RegistryEntry("item_tag", id.toString(), id.path))
            }
        }
        return RegistrySnapshot(revision, entries)
    }

    private fun Language.name(key: String, fallback: String): String =
        getOrDefault(key, fallback).trim().takeIf { it.isNotEmpty() && it != key } ?: fallback

    fun recipes(
        query: RecipeQuery,
        jeiGeneration: Int,
        lookup: (String) -> List<RecipeProcess>,
        stack: (ItemStack) -> RecipeStack?,
    ): RecipeSnapshot {
        val revision = "${revision()}:$jeiGeneration"
        if (query.revision != null && query.revision != revision) throw McpError("recipe snapshot changed")
        val processes = query.items.distinct().flatMap(lookup).distinct()
        val inventory = if (query.inventory) {
            val slots = Minecraft.getInstance().player?.inventory ?: throw McpNoPlayerError()
            (slots.items + slots.armor + slots.offhand).mapNotNull(stack)
        } else null
        val inventoryIds = inventory.orEmpty().map { it.itemId }.distinct()
        val matches = mutableMapOf<String, List<String>>()
        val candidates = mutableMapOf<String, List<RecipeStack>>()

        fun enrich(ingredient: RecipeIngredient): RecipeIngredient {
            if (ingredient.tags.isEmpty()) return ingredient
            val tags = ingredient.tags.map { tag ->
                val additional = candidates.getOrPut(tag.tagId) {
                    val id = ResourceLocation.tryParse(tag.tagId) ?: throw McpError("invalid recipe tag")
                    val key = TagKey.create(Registries.ITEM, id)
                    val ids = BuiltInRegistries.ITEM.getTagOrEmpty(key)
                        .mapTo(mutableSetOf()) { BuiltInRegistries.ITEM.getKey(it.value()).toString() }
                    val matched = inventoryIds.filter { it in ids }
                    if (query.inventory) matches[tag.tagId] = matched
                    (matched + listOfNotNull(query.ingredientItemId)).distinct().mapNotNull { itemId ->
                        if (itemId !in ids) return@mapNotNull null
                        val item = BuiltInRegistries.ITEM.get(ResourceLocation.tryParse(itemId) ?: return@mapNotNull null)
                        stack(ItemStack(item))
                    }
                }
                tag.copy(examples = (tag.examples + additional).distinctBy { it.itemId })
            }
            return ingredient.copy(tags = tags)
        }

        val recipes = processes.map { process ->
            process.copy(
                inputs = process.inputs.map(::enrich),
                catalysts = process.catalysts.map(::enrich),
                renderOnly = process.renderOnly.map(::enrich),
                shape = process.shape?.let { shape -> shape.copy(key = shape.key.mapValues { enrich(it.value) }) },
            )
        }
        if (revision != "${revision()}:$jeiGeneration") throw McpError("recipe snapshot changed")
        return RecipeSnapshot(revision, recipes, inventory, matches)
    }
}
