package calebxzau.rdi.mc.client.dm

import net.fabricmc.loader.api.FabricLoader
import net.minecraft.core.Registry
import net.minecraft.core.registries.BuiltInRegistries
import net.minecraft.core.registries.Registries

internal fun dmStaticRegistryEntries(): List<Pair<String, String>> {
    val registries = if (FabricLoader.getInstance().isModLoaded("fabric-registry-sync-v0")) {
        syncedRegistries()
    } else {
        // Minimal Fabric installs have no registry sync API. Compare the gameplay registries
        // used by both sides, excluding client settings and rendering-only registry entries.
        val keys = setOf(
            Registries.BLOCK, Registries.ITEM, Registries.FLUID, Registries.ENTITY_TYPE, Registries.BLOCK_ENTITY_TYPE,
            Registries.MOB_EFFECT, Registries.ENCHANTMENT, Registries.MENU, Registries.RECIPE_TYPE, Registries.RECIPE_SERIALIZER,
        )
        BuiltInRegistries.REGISTRY.filter { it.key() in keys }
    }
    return registries.flatMap { registry ->
        val name = registry.key().location().toString()
        registry.keySet().map { name to it.toString() }
    }
}

// This module is optional in the pack. Resolve the public Fabric API only when present;
// the Minecraft class literals are remapped by Loom.
private fun syncedRegistries(): List<Registry<*>> {
    val attributes = Class.forName("net.fabricmc.fabric.api.event.registry.RegistryAttribute")
    val holder = Class.forName("net.fabricmc.fabric.api.event.registry.RegistryAttributeHolder")
    val get = holder.getMethod("get", Registry::class.java)
    val has = holder.getMethod("hasAttribute", attributes)
    val synced = attributes.getField("SYNCED").get(null)
    val modded = attributes.getField("MODDED").get(null)
    return BuiltInRegistries.REGISTRY.filter { registry ->
        val flags = get.invoke(null, registry)
        has.invoke(flags, synced) == true && has.invoke(flags, modded) == true
    }
}

internal fun dmModLabel(namespace: String): String? =
    FabricLoader.getInstance().getModContainer(namespace)
        .map { "${it.metadata.name} ${it.metadata.version.friendlyString}" }.orElse(null)
