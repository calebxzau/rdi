package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.dm.DmSyncUi
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import com.mojang.authlib.GameProfile
import com.mojang.brigadier.arguments.IntegerArgumentType
import net.minecraft.client.Minecraft
import net.minecraft.commands.Commands
import net.minecraft.network.chat.Component
import net.minecraft.server.MinecraftServer
import net.minecraft.server.level.ServerPlayer
import net.neoforged.api.distmarker.Dist
import net.neoforged.bus.api.SubscribeEvent
import net.neoforged.fml.common.EventBusSubscriber
import net.neoforged.neoforge.event.RegisterCommandsEvent
import org.slf4j.LoggerFactory
import java.util.UUID

@EventBusSubscriber(modid = "rdi", value = [Dist.CLIENT])
object SyncChunkIntegratedCommands {
    private const val PAGE_SIZE = 10
    private val logger = LoggerFactory.getLogger(SyncChunkIntegratedCommands::class.java)
    private val ownerNames = SyncChunkOwnerNames()

    @SubscribeEvent
    @JvmStatic
    fun register(event: RegisterCommandsEvent) {
        event.dispatcher.register(
            Commands.literal("rdi").then(Commands.literal("host").then(
                Commands.literal("chunk")
                    .then(Commands.literal("help").executes { context ->
                        context.source.playerOrException.sendSystemMessage(DmSyncUi.help())
                        1
                    })
                    .then(Commands.literal("add").executes { context -> mutate(context.source.playerOrException, add = true) })
                    .then(Commands.literal("del").executes { context -> mutate(context.source.playerOrException, add = false) })
                    .then(Commands.literal("suggest").executes { context -> suggest(context.source.playerOrException, 1) }
                        .then(Commands.argument("page", IntegerArgumentType.integer(1))
                            .executes { context -> suggest(context.source.playerOrException, IntegerArgumentType.getInteger(context, "page")) }))
                    .then(Commands.literal("list").executes { context -> list(context.source.playerOrException, 1) }
                        .then(Commands.argument("page", IntegerArgumentType.integer(1))
                            .executes { context -> list(context.source.playerOrException, IntegerArgumentType.getInteger(context, "page")) }))
            ))
        )
    }

    private fun mutate(player: ServerPlayer, add: Boolean): Int {
        val accepted = if (add) SyncChunkService.add(player) else SyncChunkService.remove(player)
        if (!accepted) player.sendSystemMessage(Component.literal("暂时无法修改标记，请稍后再试"))
        return if (accepted) 1 else 0
    }

    private fun suggest(player: ServerPlayer, page: Int): Int {
        fun message(text: String) = player.sendSystemMessage(Component.literal(text))
        val entries = SyncChunkService.suggestions(player)
            ?: return 0.also { message("标记列表暂不可用，请稍后再试") }
        if (entries.isEmpty()) return 1.also { message("暂时没有发现需要标记的建筑区域") }
        val pages = maxOf(1, (entries.size + PAGE_SIZE - 1) / PAGE_SIZE)
        if (page > pages) return 0.also { message("页码超出范围，有效页码1至$pages") }
        message("发现${entries.size}个可能需要保留的区域（第${page}/${pages}页）。请前往下列位置标记。")
        entries.drop((page - 1) * PAGE_SIZE).take(PAGE_SIZE).forEach { (key, reasons) ->
            message("${location(key)}（${reasons.joinToString("、") { it.label }}）")
        }
        if (page < pages) player.sendSystemMessage(DmSyncUi.suggestionsPage(page + 1))
        return 1
    }

    private fun list(player: ServerPlayer, page: Int): Int {
        val entries = SyncChunkService.entries(player.server).sortedWith(compareBy({ it.key.dimensionId }, { it.key.chunkX }, { it.key.chunkZ }, { it.ownerId.toString() }))
        val limits = SyncChunkService.limits(player.server)
            ?: return 0.also { player.sendSystemMessage(Component.literal("标记列表暂不可用，请稍后再试")) }
        val pages = maxOf(1, (entries.size + PAGE_SIZE - 1) / PAGE_SIZE)
        if (page > pages) {
            player.sendSystemMessage(Component.literal("页码超出范围，有效页码：1-$pages"))
            return 0
        }
        val shown = entries.drop((page - 1) * PAGE_SIZE).take(PAGE_SIZE)
        val header = "已标记区域：${entries.size}/${limits.maxTotal}，第${page}/${pages}页"
        val server = player.server
        val owners = shown.map { it.ownerId }.distinct()
        val local = owners.mapNotNull { id -> localName(server, id)?.let { id to it } }.toMap()
        val missing = owners.filterNot(local::containsKey)
        if (missing.isEmpty()) {
            send(player, header, shown, local)
            return 1
        }
        // Owners the server cannot name are asked of the RDI master off the server thread; the page
        // follows once they are named or the lookup times out, still in order.
        ownerNames.lookup(missing, ::fetchName).thenAccept { fetched ->
            server.execute {
                if (!server.isRunning) return@execute
                fetched.forEach { (id, name) -> server.profileCache?.add(GameProfile(id, name)) }
                if (!player.hasDisconnected()) send(player, header, shown, local + fetched)
            }
        }.exceptionally { error ->
            logger.error("Cannot list the sync chunks of page {}", page, error)
            null
        }
        return 1
    }

    /** An online player's name, or one the server's user cache remembers; both are in memory. */
    private fun localName(server: MinecraftServer, id: UUID): String? =
        server.playerList.getPlayer(id)?.gameProfile?.name ?: server.profileCache?.get(id)?.orElse(null)?.name

    /**
     * Blocks on the RDI master: call it off the server thread only. The game's own session service asks
     * the RDI master; the integrated server's `sessionService` is vanilla's and would ask Mojang.
     */
    private fun fetchName(id: UUID): Result<String> = runCatching {
        Minecraft.getInstance().minecraftSessionService.fetchProfile(id, false)?.profile()?.name ?: error("no profile for $id")
    }

    private fun send(player: ServerPlayer, header: String, shown: List<DmSyncChunkEntry>, names: Map<UUID, String>) {
        player.sendSystemMessage(Component.literal(header))
        shown.forEach { entry ->
            val owner = names[entry.ownerId] ?: "未知玩家"
            player.sendSystemMessage(Component.literal("${location(entry.key)}（$owner）"))
        }
    }

    internal fun location(key: SyncChunkKey): String {
        val dimension = when (key.dimensionId) {
            "minecraft:overworld" -> "主世界"
            "minecraft:the_nether" -> "下界"
            "minecraft:the_end" -> "末地"
            else -> key.dimensionId
        }
        return "$dimension X=${key.chunkX * 16 + 8} Z=${key.chunkZ * 16 + 8}"
    }
}
