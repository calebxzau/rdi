package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkEntry
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkLimits
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkMutation
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkSnapshot
import calebxzau.rdi.mc.client.syncchunk.SyncChunkClientEvents
import calebxzau.rdi.mc.client.syncchunk.SyncChunkIntegratedCommands
import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import com.mojang.brigadier.CommandDispatcher
import net.minecraft.SharedConstants
import net.minecraft.client.gui.screens.DisconnectedScreen
import net.minecraft.client.gui.screens.Screen
import net.minecraft.commands.CommandBuildContext
import net.minecraft.commands.CommandSourceStack
import net.minecraft.commands.Commands
import net.minecraft.core.RegistryAccess
import net.minecraft.network.chat.ClickEvent
import net.minecraft.network.chat.Component
import net.minecraft.server.Bootstrap
import net.minecraft.world.flag.FeatureFlags
import net.neoforged.fml.loading.LoadingModList
import net.neoforged.neoforge.client.event.RegisterClientCommandsEvent
import net.neoforged.neoforge.event.RegisterCommandsEvent
import java.net.URI
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue

class DmJoinScreenTest {
    private val id = UUID.fromString("019b93c4-7e00-7000-8000-000000000001")
    private fun host(state: String?, port: Int? = null, takeover: String? = null) =
        DmHostInfo(id, "房间", state, port, takeover = takeover)

    @Test
    fun returningToTheMenuKeepsTheSelectedHostWithoutAutomaticallyJoiningAgain() {
        val parent = object : Screen(Component.empty()) {}
        val launch = DmLaunch(id.toString())
        assertEquals("进入房间", launch.label)
        val first = assertIs<DmJoinScreen>(launch.screen(parent, automatic = true))
        assertEquals(id, first.initialHostId)
        assertEquals(launch, first.launch)
        launch.remember(host("Offline"))
        launch.remember(host("Online").copy(id = UUID(1, 2), name = "其他房间"))
        assertEquals("进入房间 · 房间", launch.label)
        assertNull(launch.screen(parent, automatic = true))
        val retry = assertIs<DmJoinScreen>(launch.screen(parent))
        assertEquals(id, retry.initialHostId)
        assertEquals(launch, retry.launch)
        assertNull(launch.screen(parent, automatic = true))
        assertIs<DisconnectedScreen>(DmLaunch("invalid").screen(parent))
    }

    @Test
    fun failedDirectTicketRenewalReturnsToNormalJoinWithOnlyTheMatchingLaunch() {
        val parent = object : Screen(Component.empty()) {}
        val launch = DmLaunch(id.toString())
        val accelerated = DmJoinTarget(
            id, DmConfig(URI("https://master.test/")), "forwarder.test", 32847, 35001, "房间",
            "forwarder.test:35001", "first", null, DmEndpoint.parse("direct.test:15567").getOrThrow(), launch,
        )
        val screen = accelerated.retryScreen(parent)
        assertSame(launch, screen.launch)
        assertEquals(id, screen.initialHostId)
        val tickets = DmTicketClient({ _, _ -> Result.failure(DmLoginExpiredException()) })
        assertFailsWith<DmLoginExpiredException> { screen.consumeRetry()!!.retryDirect(tickets) }
        assertNull(screen.consumeRetry())

        val manual = accelerated.copy(launch = null).retryScreen(parent)
        assertNull(manual.launch)
        assertEquals(id, manual.initialHostId)
        assertNull(accelerated.copy(launch = DmLaunch(UUID(1, 2).toString())).retryScreen(parent).launch)
    }

    @Test
    fun simultaneousConnectionsConsumeOnlyTheirOwnGuestTicket() {
        val first = DmServerData("test", "localhost", 1, id, "first")
        val second = DmServerData("test", "localhost", 2, id, "second")
        assertEquals("second", second.takeJoinTicket())
        assertEquals("first", first.takeJoinTicket())
        assertNull(first.takeJoinTicket())
        assertNull(second.takeJoinTicket())
    }

    @Test
    fun pauseMenuDistinguishesUnloadedEmptyAndConfirmedLists() {
        assertTrue(DmSyncUi.chunkLabel(null, null).contains("未加载"))
        assertTrue(DmSyncUi.chunkLabel(0, false).contains("还没有标记"))
        assertTrue(DmSyncUi.chunkLabel(7, true).contains("当前区块已标记"))
        assertTrue(DmSyncUi.chunkLabel(7, false).contains("当前区块未标记"))
        assertTrue(DmSyncUi.chunkLabel(7, null).contains("状态未知"))
        assertTrue(DmSyncUi.confirmationLabel(null).contains("尚未确认"))
        assertTrue(DmSyncUi.confirmationLabel(0).contains("0秒前"))
    }

    @Test
    fun welcomeOffersActionsAndKeepsDetailsInHelp() {
        // HoverEvent initializes the item and entity codecs, even for text-only hints.
        if (LoadingModList.get() == null) LoadingModList.of(emptyList(), emptyList(), emptyList(), emptyList(), emptyMap())
        SharedConstants.tryDetectVersion()
        Bootstrap.bootStrap()
        val build = CommandBuildContext.simple(RegistryAccess.EMPTY, FeatureFlags.DEFAULT_FLAGS)
        val client = CommandDispatcher<CommandSourceStack>()
        val server = CommandDispatcher<CommandSourceStack>()
        SyncChunkClientEvents.registerCommands(RegisterClientCommandsEvent(client, build))
        SyncChunkIntegratedCommands.register(RegisterCommandsEvent(server, Commands.CommandSelection.INTEGRATED, build))
        fun actions(message: Component) = message.siblings.mapNotNull { part ->
            part.style.clickEvent?.let {
                assertEquals(ClickEvent.Action.RUN_COMMAND, it.action)
                assertTrue(part.style.hoverEvent != null)
                val dispatcher = if (it.value.startsWith("/syncchunk ")) client else server
                assertTrue(dispatcher.findNode(it.value.removePrefix("/").split(' '))?.command != null, it.value)
                it.value
            }
        }
        val welcome = DmSyncUi.welcome()
        assertEquals(listOf("/rdi host chunk add", "/syncchunk show", "/rdi host chunk help"), actions(welcome))
        assertTrue("[标记当前区块] [查看已标记区块]" in welcome.string)
        assertTrue(welcome.string.contains("可能会消失"))
        for (detail in listOf("单人", "同步区块", "3×3", "DM", "/rdi", "房间ID")) assertFalse(detail in welcome.string)
        val help = DmSyncUi.help()
        assertTrue("[显示当前区块边界]" in help.string)
        assertTrue("周围8个" in help.string && "16×16" in help.string)
        assertEquals(listOf("/syncchunk here", "/rdi host chunk add", "/syncchunk show"), actions(help))
        assertTrue("先走到那里" in DmSyncUi.constructionHint(false).string)
        assertEquals(listOf("/rdi host chunk add"), actions(DmSyncUi.constructionHint(true)))
        assertTrue(server.findNode(listOf("rdi", "host", "chunk", "suggest"))?.command != null)
    }

    @Test
    fun confirmationUsesActualQuotaAndAccountsForMovingDuringRequest() {
        val key = SyncChunkKey("minecraft:overworld", 1, -2)
        val snapshot = DmSyncChunkSnapshot(2, listOf(DmSyncChunkEntry(key, id)), DmSyncChunkLimits(19))
        val result = DmSyncChunkMutation(snapshot, DmSyncChunkMutation.Outcome.Added)
        assertEquals("已标记当前区块，换房主后也会保留。已标记1/19个区块。", DmSyncUi.confirmation(result, true).string)
        assertTrue("已标记刚才所在的区块" in DmSyncUi.confirmation(result, false).string)
    }
}
