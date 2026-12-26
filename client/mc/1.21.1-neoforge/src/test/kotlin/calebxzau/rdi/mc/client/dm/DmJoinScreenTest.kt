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
import java.io.IOException
import java.net.URI
import java.util.UUID
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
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
    fun cancelledOrReplacedConnectionsCannotReuseTheGuestTicket() {
        val config = DmConfig(URI("http://127.0.0.1:15566/"))
        val address = "127.0.0.1:25565"
        val guest = DmParticipantSession
        try {
            guest.expect(id, config, address, "first", null)
            guest.onConnecting(address)
            assertEquals(id, guest.expectedHostId(address))
            guest.onTitle()
            assertNull(guest.takeHelloTicket())
            assertNull(guest.expectedHostId(address))
            guest.expect(id, config, address, "second", null)
            guest.onConnecting(address)
            assertEquals("second", guest.takeHelloTicket())
            assertNull(guest.takeHelloTicket())
            guest.onConnecting(address)
            assertNull(guest.expectedHostId(address))
            guest.expect(id, config, address, "third", null)
            guest.onConnecting("127.0.0.1:25566")
            assertNull(guest.takeHelloTicket())
            guest.onConnecting(address)
            assertNull(guest.takeHelloTicket())
        } finally {
            guest.stop()
        }
    }

    @Test
    fun offlineHostOpensWithoutAskingForAnIdOrAnotherClick() {
        val offline = host("Offline")
        val result = DmAutoOpenService.waitForHost({ Result.success(offline) }, { error(it) }, sleep = { error("unexpected wait") })
        assertTrue(result.canOfferTakeover())
    }

    @Test
    fun onlyOnlineHostsWithAValidPortCanBeJoined() {
        assertEquals(25565, host("Online", 25565).joinPort())
        for (port in listOf(null, 0, 65536)) assertNull(host("Online", port).joinPort())
        for (state in listOf("Leaving", "Unavailable", "Offline", null)) {
            assertNull(host(state, 25565).joinPort())
        }
        assertTrue(host("Leaving", 25565).waitMessage().contains("保存"))
        assertFalse(host("Leaving").canOfferTakeover())
        assertFalse(host("Unavailable").canOfferTakeover())
        assertFalse(host("Offline", takeover = "Claimed").canOfferTakeover())
        assertTrue(host("Offline").canOfferTakeover())
        assertTrue(host("Offline", takeover = "Electing").canOfferTakeover())
    }

    @Test
    fun autoOpenWaitsThroughTemporaryFailuresAndHostTransitions() {
        val online = host("Online", 25565)
        val replies = listOf(
            Result.failure(IOException("timeout")),
            Result.failure(DmHttpStatusException(503)),
            Result.success(host("Unavailable")),
            Result.success(host("Leaving", 25565)),
            Result.success(host("Offline", takeover = "Claimed")),
            Result.success(online),
        ).iterator()
        val messages = mutableListOf<String>()
        val result = DmAutoOpenService.waitForHost(replies::next, messages::add, sleep = {})
        assertEquals(online, result)
        assertEquals(4, messages.size)
        assertTrue(messages.any { it.contains("保存") })
        assertTrue(messages.any { it.contains("自动进入") })
    }

    @Test
    fun autoOpenStopsAtDeadlineOrPermanentError() {
        var seconds = 0L
        assertFailsWith<IllegalStateException> {
            DmAutoOpenService.waitForHost(
                query = { Result.success(host("Unavailable")) },
                showMessage = {},
                nanoTime = { TimeUnit.SECONDS.toNanos(seconds) },
                sleep = { seconds++ },
            )
        }
        assertEquals(120L, seconds)
        assertFailsWith<DmHttpStatusException> {
            DmAutoOpenService.waitForHost({ Result.failure(DmHttpStatusException(403)) }, {}, sleep = { error("unexpected retry") })
        }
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
