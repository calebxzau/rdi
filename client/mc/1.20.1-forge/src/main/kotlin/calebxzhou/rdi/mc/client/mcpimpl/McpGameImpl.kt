package calebxzhou.rdi.mc.client.mcpimpl

import calebxzau.mc.common2021.mcp.GameHostRequests
import calebxzau.mc.common2021.mcp.GameSnapshots
import calebxzau.rdi.mc.v20.client.mcp.McpGame20
import calebxzhou.rdi.mc.client.mcp.McpGameInterface
import calebxzhou.rdi.mc.common2.mcp.McpBadRequestError
import calebxzhou.rdi.mc.common2.mcp.model.*
import net.minecraftforge.fml.ModList

object McpGameImpl : McpGame20() {

    override val operations by lazy {
        McpGameInterface.supportedOperations(jei = ModList.get().isLoaded("jei"), quests = false)
    }
    private val hostRequests = GameHostRequests { McpNetwork.sendToServer(it) }

    override fun send(packet: McpC2SNetPacket) = hostRequests.send(packet)

    fun complete(packet: McpS2CNetPacket) = hostRequests.complete(packet)

    fun disconnect() = hostRequests.disconnect()

    override fun blockFind(req: BlockFindQ): Result<BlockFindP> = BlockMcpImpl.find(req)

    override fun blockFetchBox(req: BlockFetchBoxQ): Result<BlockFetchBoxP> = BlockMcpImpl.fetchBox(req)

    override fun recipes(req: RecipeQuery): Result<RecipeSnapshot> = runCatching {
        RecipeProcessIndex.query(req)
    }

    override fun registry(req: RegistrySnapshotQ): Result<RegistrySnapshot> = runCatching {
        GameSnapshots.registry(req)
    }

    override fun modIds(): Result<List<String>> = runCatching {
        ModList.get().mods.map { it.modId }
    }

    override fun modInfo(id: String): Result<ModInfo> = runCatching {
        val mod = ModList.get().getModContainerById(id).orElseThrow {
            McpBadRequestError("unknown mod $id")
        }.modInfo
        ModInfo(
            id = mod.modId,
            name = mod.displayName,
            version = mod.version.toString(),
            description = mod.description,
            dependencies = mod.dependencies.map { dep ->
                ModDependency(
                    id = dep.modId,
                    versionRange = dep.versionRange.toString(),
                    type = if (dep.isMandatory) "mandatory" else "optional",
                    ordering = dep.ordering.name.lowercase(),
                    side = dep.side.name.lowercase(),
                )
            },
        )
    }

}
