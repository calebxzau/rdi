package calebxzau.rdi.mc.client.dm

import net.minecraftforge.fml.ModList
import net.minecraftforge.registries.RegistryManager

internal fun dmStaticRegistryEntries(): List<Pair<String, String>> =
    RegistryManager.getRegistryNamesForSyncToClient().flatMap { name ->
        val registry = RegistryManager.ACTIVE.getRegistry<Any>(name)
        registry.keys.map { name.toString() to it.toString() }
    }

internal fun dmModLabel(namespace: String): String? =
    ModList.get().getModContainerById(namespace)
        .map { "${it.modInfo.displayName} ${it.modInfo.version}" }.orElse(null)
