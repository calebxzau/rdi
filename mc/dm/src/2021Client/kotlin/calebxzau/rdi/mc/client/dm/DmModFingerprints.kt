package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.server.MinecraftServer
import net.minecraft.server.RegistryLayer
import java.util.UUID

/** Reads this game's registries; kept apart from [DmModFingerprint] so tests never load them. */
object DmModFingerprints {
    @Volatile private var cachedRegistries: DmModFingerprint.Part? = null

    /**
     * The static part, taken once at the first title screen: while connected to a server the
     * synced registries hold that server's entries instead of this game's.
     */
    fun registries(): DmModFingerprint.Part = cachedRegistries ?: synchronized(this) {
        cachedRegistries ?: DmModFingerprint.part(dmStaticRegistryEntries()).also { cachedRegistries = it }
    }

    /** Without [server] only the static part; with it, also the open world's data pack registries. */
    fun local(server: MinecraftServer?): DmModFingerprint {
        val registries = registries()
        val world = server?.let {
            val layers = it.registries()
            DmModFingerprint.part(
                listOf(RegistryLayer.WORLDGEN, RegistryLayer.DIMENSIONS).flatMap { layer ->
                    layers.getLayer(layer).registries().toList().flatMap { entry ->
                        val name = entry.key().location().toString()
                        entry.value().keySet().map { key -> name to key.toString() }
                    }
                },
            )
        }
        val namespaces = registries.namespaces.keys + world?.namespaces?.keys.orEmpty()
        val labels = namespaces.mapNotNull { namespace ->
            dmModLabel(namespace)?.let { namespace to it }
        }.toMap()
        return DmModFingerprint(registries, world, labels)
    }

    /** The player's RDI id, recorded as who created the room or last changed its mods. */
    fun playerId(): UUID = requireNotNull(Minecraft.getInstance().user.profileId) { "当前玩家未登录" }
}
