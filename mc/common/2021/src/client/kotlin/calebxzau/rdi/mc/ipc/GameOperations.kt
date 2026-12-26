package calebxzau.rdi.mc.ipc

import calebxzau.mc.common2021.mcp.onGameThread
import calebxzau.rdi.mc.ipc.IpcClient.Reply
import calebxzau.rdi.mc.ipc.IpcMeta.Codec
import calebxzhou.rdi.mc.client.mcp.McpGameInterface
import calebxzhou.rdi.mc.client.mcp.send
import calebxzhou.rdi.mc.common2.mcp.McpBadArgsError
import calebxzhou.rdi.mc.common2.mcp.McpError
import calebxzhou.rdi.mc.common2.mcp.model.*
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonObject
import org.slf4j.LoggerFactory
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeoutException

internal class GameOperations(private val game: McpGameInterface) {
    private val json = Json { encodeDefaults = true }
    private val logger = LoggerFactory.getLogger("rdi-game-api")
    private val modId = Regex("[a-z0-9_.-]+")

    fun available(features: Set<String>): Set<String> = game.operations.filterTo(mutableSetOf()) { method ->
        if (method == "screenshot.capture") "screenshot.v1" in features else "game.v1" in features
    }

    fun request(method: String, body: ByteArray): CompletableFuture<Reply> {
        // Waiting for commands and host responses must leave the IPC dispatcher and game thread free.
        val result = CompletableFuture<Reply>()
        val worker = Thread.startVirtualThread {
            try {
                result.complete(execute(method, json.parseToJsonElement(body.decodeToString()).jsonObject))
            } catch (error: Throwable) {
                val code = when {
                    error is TimeoutException || error.cause is TimeoutException -> "TIMEOUT"
                    error is IllegalArgumentException || error is McpBadArgsError -> "INVALID_PARAMS"
                    error is McpError || error is IllegalStateException -> "GAME_ERROR"
                    else -> "INTERNAL_ERROR"
                }
                if (!result.isCancelled) {
                    if (code == "INTERNAL_ERROR") logger.error("Game operation failed: {}", method, error)
                    result.complete(Reply.Error(code, error.message ?: error.javaClass.simpleName))
                }
            }
        }
        result.whenComplete { _, _ -> if (result.isCancelled) worker.interrupt() }
        return result
    }

    private fun execute(method: String, params: JsonObject): Reply {
        return when (method) {
            "player.get" -> read(params, game::playerInfo)
            "inventory.get" -> read(params, game::inventory)
            "inventory.slot" -> read<InventorySlotQ, String>(params) {
                require(it.slotId >= 0) { "invalid slot id" }
                game.inventorySlot(it)
            }
            "screen.get" -> call(params, game::screenRead)
            "screen.click" -> call<ScreenClickQ, ScreenSnapshot>(params) {
                require(it.button in 0..2 && it.widget >= 0) { "invalid mouse button or widget" }
                game.screenClick(it)
            }
            "screen.click_at" -> call<ScreenClickAtQ, ScreenSnapshot>(params) {
                require(it.button in 0..2) { "invalid mouse button" }
                game.screenClickAt(it)
            }
            "screen.type" -> call<ScreenTypeQ, ScreenSnapshot>(params) {
                require(it.widget >= 0) { "invalid widget" }
                game.screenType(it)
            }
            "screen.key" -> call<ScreenKeyQ, ScreenSnapshot>(params, game::screenKey)
            "screen.scroll" -> call<ScreenScrollQ, ScreenSnapshot>(params, game::screenScroll)
            "screenshot.capture" -> {
                require(params.isEmpty()) { "screenshot.capture takes no parameters" }
                val png = game.screenshotPngData().getOrThrow()
                Reply.Success(Codec.JSON_BIN, IpcMeta.joinJsonBin("""{"mimeType":"image/png"}""", png))
            }
            "command.execute" -> call<CommandQ, CommandResult>(params, game::runCommand)
            "mods.list" -> read(params, game::modIds)
            "mods.get" -> read<ModInfoQ, ModInfo>(params) {
                val id = it.id.trim()
                require(modId.matches(id)) { "invalid mod id" }
                game.modInfo(id)
            }
            "quest.chapters" -> read(params, game::questChapterList)
            "quest.list" -> read<QuestOfChapterQ, List<Quest>>(params) {
                val id = it.id.trim()
                require(id.isNotEmpty()) { "empty quest chapter id" }
                game.questsOfChapter(id)
            }
            "recipe.query" -> read<RecipeQuery, RecipeSnapshot>(params) {
                require(it.items.isNotEmpty() && it.items.none(String::isBlank)) { "missing recipe item id" }
                game.recipes(it)
            }
            "registry.snapshot" -> read<RegistrySnapshotQ, RegistrySnapshot>(params, game::registry)
            "block.find" -> read<BlockFindQ, BlockFindP>(params, game::blockFind)
            "block.fetch_box" -> read<BlockFetchBoxQ, BlockFetchBoxP>(params, game::blockFetchBox)
            "block.harvest_result" -> host<BlockHarvestResultQ>(params) { require(it.invSlot >= 0) }
            "block.place_box" -> host<BlockPlaceBoxQ>(params)
            "block.place_discrete" -> host<BlockPlaceDiscreteQ>(params) { require(it.targets.isNotEmpty()) }
            "block.break_box" -> host<BlockBreakBoxQ>(params) { require((it.toolInvSlot ?: 0) >= 0) }
            "block.break_discrete" -> host<BlockBreakDiscreteQ>(params) {
                require(it.poses.isNotEmpty() && (it.toolInvSlot ?: 0) >= 0)
            }
            "block.use_item" -> host<BlockUseItemQ>(params) {
                require(it.invSlot >= 0 && it.face in setOf("up", "down", "north", "south", "east", "west"))
                require(it.hitX in 0.0..1.0 && it.hitY in 0.0..1.0 && it.hitZ in 0.0..1.0)
            }
            "container.list" -> host<ContainerSlotListQ>(params) { require(it.poses.isNotEmpty()) }
            "container.move" -> host<ContainerMoveQ>(params) {
                require(it.groups.isNotEmpty())
                it.groups.forEach { group ->
                    require(group.moves.isNotEmpty())
                    group.moves.forEach { move ->
                        require(move.fromSlotId >= 0 && (move.toSlotId ?: 0) >= 0 && (move.count ?: 1) > 0)
                    }
                }
            }
            "container.drop" -> host<ContainerDropItemQ>(params) { require(it.count > 0 && it.source.slotId >= 0) }
            "craft.execute" -> host<CraftQ>(params) { require(it.times > 0) }
            else -> Reply.Error("METHOD_NOT_FOUND", method)
        }
    }

    private inline fun <reified T> read(params: JsonObject, crossinline action: () -> Result<T>): Reply {
        require(params.isEmpty()) { "unexpected parameters" }
        return encode(onGameThread { action().getOrThrow() })
    }

    private inline fun <reified Q, reified T> read(params: JsonObject, crossinline action: (Q) -> Result<T>): Reply {
        val request = json.decodeFromJsonElement<Q>(params)
        return encode(onGameThread { action(request).getOrThrow() })
    }

    private inline fun <reified T> call(params: JsonObject, action: () -> Result<T>): Reply {
        require(params.isEmpty()) { "unexpected parameters" }
        return encode(action().getOrThrow())
    }

    private inline fun <reified Q, reified T> call(params: JsonObject, action: (Q) -> Result<T>): Reply {
        return encode(action(json.decodeFromJsonElement<Q>(params)).getOrThrow())
    }

    private inline fun <reified Q : Any> host(params: JsonObject, validate: (Q) -> Unit = {}): Reply {
        val request = json.decodeFromJsonElement<Q>(params)
        validate(request)
        return encode(game.send(request).getOrThrow())
    }

    private inline fun <reified T> encode(value: T): Reply =
        Reply.Success(Codec.JSON, json.encodeToString(value).encodeToByteArray())
}
