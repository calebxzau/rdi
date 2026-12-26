package calebxzhou.rdi.mc.client.mcp

import calebxzhou.rdi.mc.common2.mcp.McpError
import calebxzhou.rdi.mc.common2.mcp.json
import calebxzhou.rdi.mc.common2.mcp.model.*
import kotlinx.serialization.encodeToString
import java.util.UUID

interface McpGameInterface {
    val operations: Set<String>

    fun send(packet: McpC2SNetPacket): Result<String> = unsupported()

    fun inventory(): Result<InventoryListP>

    fun inventorySlot(req: InventorySlotQ): Result<String>

    fun blockFind(req: BlockFindQ): Result<BlockFindP> = unsupported()

    fun blockFetchBox(req: BlockFetchBoxQ): Result<BlockFetchBoxP> = unsupported()

    fun playerInfo(): Result<PlayerInfo>

    fun recipes(req: RecipeQuery): Result<RecipeSnapshot> = unsupported()

    fun registry(req: RegistrySnapshotQ): Result<RegistrySnapshot> = unsupported()

    fun screenshotPngData(): Result<ByteArray>

    fun modIds(): Result<List<String>> = unsupported()

    fun modInfo(id: String): Result<ModInfo> = unsupported()

    fun questChapterList(): Result<List<QuestChapter>> = unsupported()

    fun questsOfChapter(chapterId: String): Result<List<Quest>> = unsupported()

    fun gameVersion(): String

    fun screenRead(): Result<ScreenSnapshot>

    fun screenClick(req: ScreenClickQ): Result<ScreenSnapshot>

    fun screenClickAt(req: ScreenClickAtQ): Result<ScreenSnapshot>

    fun screenType(req: ScreenTypeQ): Result<ScreenSnapshot>

    fun screenKey(req: ScreenKeyQ): Result<ScreenSnapshot>

    fun screenScroll(req: ScreenScrollQ): Result<ScreenSnapshot>

    fun runCommand(req: CommandQ): Result<CommandResult>

    companion object {
        val localOperations = setOf(
            "player.get", "inventory.get", "inventory.slot", "screenshot.capture", "command.execute",
            "screen.get", "screen.click", "screen.click_at", "screen.type", "screen.key", "screen.scroll",
        )
        private val hostOperations = localOperations + setOf(
            "mods.list", "mods.get", "registry.snapshot",
            "block.find", "block.fetch_box", "block.harvest_result", "block.place_box", "block.place_discrete",
            "block.break_box", "block.break_discrete", "block.use_item", "container.list", "container.move",
            "container.drop", "craft.execute",
        )

        fun supportedOperations(jei: Boolean, quests: Boolean): Set<String> = buildSet {
            addAll(hostOperations)
            if (jei) add("recipe.query")
            if (quests) addAll(listOf("quest.chapters", "quest.list"))
        }
    }
}

private fun <T> unsupported(): Result<T> = Result.failure(McpError("operation unavailable on this game version"))

inline fun <reified Q : Any> McpGameInterface.send(req: Q): Result<String> {
    return runCatching {
        McpC2SNetPacket(
            reqId = UUID.randomUUID().toString(),
            className = Q::class.java.name,
            reqJson = json.encodeToString(req),
        )
    }.mapCatching { packet ->
        send(packet).getOrThrow()
    }
}
