package calebxzau.rdi.mc.client.dm

import net.minecraft.core.registries.BuiltInRegistries
import net.neoforged.fml.ModList

internal fun dmStaticRegistryEntries(): List<Pair<String, String>> =
    BuiltInRegistries.REGISTRY.filter { it.doesSync() }.flatMap { registry ->
        val name = registry.key().location().toString()
        registry.keySet().map { name to it.toString() }
    }

internal fun dmModLabel(namespace: String): String? =
    ModList.get().getModContainerById(namespace)
        .map { "${it.modInfo.displayName} ${it.modInfo.version}" }.orElse(null)
