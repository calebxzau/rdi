package calebxzhou.rdi.mc.client.mcpimpl211

import calebxzau.mc.common2021.mc
import calebxzau.mc.common2021.mcp.GameHostRequests
import calebxzau.mc.common2021.mcp.GameSnapshots
import calebxzau.mc.common2021.mcp.McpCommandControl
import calebxzau.mc.common2021.mcp.McpScreenControl
import calebxzau.mc.common2021.resId
import calebxzhou.rdi.mc.client.RDIMain
import calebxzhou.rdi.mc.client.mcp.McpGameInterface
import calebxzhou.rdi.mc.common2.mcp.McpBadRequestError
import calebxzhou.rdi.mc.common2.mcp.McpError
import calebxzhou.rdi.mc.common2.mcp.McpBadSlotError
import calebxzhou.rdi.mc.common2.mcp.McpNoPlayerError
import calebxzhou.rdi.mc.common2.mcp.model.*
import com.mojang.blaze3d.pipeline.RenderCall
import com.mojang.blaze3d.systems.RenderSystem
import net.minecraft.client.Screenshot
import net.minecraft.world.item.ItemStack
import net.neoforged.fml.ModList
import net.neoforged.neoforge.network.PacketDistributor
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

object McpGameImpl : McpGameInterface {

    override val operations by lazy {
        val mods = ModList.get()
        McpGameInterface.supportedOperations(jei = mods.isLoaded("jei"), quests = mods.isLoaded("ftbquests"))
    }
    private val hostRequests = GameHostRequests { PacketDistributor.sendToServer(McpNetPayload211.fromC2S(it)) }

    override fun send(packet: McpC2SNetPacket) = hostRequests.send(packet)

    fun complete(packet: McpS2CNetPacket) = hostRequests.complete(packet)

    fun disconnect() = hostRequests.disconnect()

    override fun inventory(): Result<InventoryListP> = runCatching {
        val inventory = mc.player?.inventory ?: throw McpNoPlayerError()
        InventoryListP(
            inv = inventory.items.mapIndexed(::slot),
            armor = inventory.armor.mapIndexed(::slot),
            offhand = inventory.offhand.mapIndexed(::slot),
        )
    }


    override fun inventorySlot(req: InventorySlotQ): Result<String> = runCatching {
        val player = mc.player ?: throw McpNoPlayerError()
        val stacks = when (req.compart) {
            InventoryCompart.INV -> player.inventory.items
            InventoryCompart.ARMOR -> player.inventory.armor
            InventoryCompart.OFFHAND -> player.inventory.offhand
        }
        val stack = stacks.getOrNull(req.slotId) ?: throw McpBadSlotError()
        val snbt = stack.saveOptional(player.registryAccess()).toString()
        "${stack}\n${snbt}"
    }

    override fun blockFind(req: BlockFindQ): Result<BlockFindP> = BlockMcpImpl.find(req)

    override fun blockFetchBox(req: BlockFetchBoxQ): Result<BlockFetchBoxP> = BlockMcpImpl.fetchBox(req)

    override fun playerInfo(): Result<PlayerInfo> = runCatching {
        val player = mc.player ?: throw McpNoPlayerError()
        PlayerInfo(
            dim = player.level().dimension().location().toString(),
            uuid = player.uuid.toString(),
            name = player.name.string,
            pos = EntityPos(player.x, player.y, player.z, player.yRot, player.xRot),
            health = player.health,
            maxHealth = player.maxHealth,
            food = player.foodData.foodLevel,
            gameMode = mc.gameMode?.playerMode?.getName() ?: "unknown",
        )
    }

    override fun recipes(req: RecipeQuery): Result<RecipeSnapshot> = runCatching {
        RecipeProcessIndex.query(req)
    }

    override fun registry(req: RegistrySnapshotQ): Result<RegistrySnapshot> = runCatching {
        GameSnapshots.registry(req)
    }

    override fun screenshotPngData(): Result<ByteArray> = runCatching {
        val future = CompletableFuture<ByteArray>()
        val capture = RenderCall {
            try {
                val image = Screenshot.takeScreenshot(mc.getMainRenderTarget())
                RDIMain.SCREENSHOT_EXECUTOR.execute {
                    try {
                        image.use {
                            future.complete(it.asByteArray())
                        }
                    } catch (e: Throwable) {
                        future.completeExceptionally(e)
                    }
                }
            } catch (e: Throwable) {
                future.completeExceptionally(e)
            }
        }
        if (RenderSystem.isOnRenderThread()) {
            capture.execute()
        } else {
            RenderSystem.recordRenderCall(capture)
        }
        future.get(5, TimeUnit.SECONDS)
    }.recoverCatching { e ->
        if (e is InterruptedException) {
            Thread.currentThread().interrupt()
        }
        throw when (e) {
            is TimeoutException -> McpError("screenshot timeout")
            is InterruptedException -> McpError("screenshot interrupted")
            else -> e
        }
    }

    override fun modIds(): Result<List<String>> = runCatching {
        ModList.get().getSortedMods().map { it.modInfo.modId }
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
                    type = dep.type.name.lowercase(),
                    ordering = dep.ordering.name.lowercase(),
                    side = dep.side.name.lowercase(),
                )
            },
        )
    }

    override fun questChapterList(): Result<List<QuestChapter>> = runCatching {
        mc.player ?: throw McpNoPlayerError()
        FtbQuestsMcpBridge.questChapterList()
    }

    override fun questsOfChapter(chapterId: String): Result<List<Quest>> = runCatching {
        val player = mc.player ?: throw McpNoPlayerError()
        FtbQuestsMcpBridge.questsOfChapter(chapterId, player.uuid)
    }

    override fun gameVersion() = "1.21.1"

    private fun slot(id: Int, stack: ItemStack): ContainerSlot {
        return if (stack.isEmpty) {
            ContainerSlot.empty(id)
        } else {
            ContainerSlot(id, stack.item.resId.toString(), stack.count)
        }
    }

    private val screenControl = McpScreenControl(McpScreenPlatform211)

    override fun screenRead(): Result<ScreenSnapshot> = screenControl.read()

    override fun screenClick(req: ScreenClickQ): Result<ScreenSnapshot> = screenControl.click(req)

    override fun screenClickAt(req: ScreenClickAtQ): Result<ScreenSnapshot> = screenControl.clickAt(req)

    override fun screenType(req: ScreenTypeQ): Result<ScreenSnapshot> = screenControl.type(req)

    override fun screenKey(req: ScreenKeyQ): Result<ScreenSnapshot> = screenControl.key(req)

    override fun screenScroll(req: ScreenScrollQ): Result<ScreenSnapshot> = screenControl.scroll(req)

    override fun runCommand(req: CommandQ): Result<CommandResult> = McpCommandControl.run(req)
}
