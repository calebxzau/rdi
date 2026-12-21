package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.DmHostTunnel.TerminalFailure
import kotlin.test.Test
import kotlin.test.assertEquals

class DmHostTunnelTest {
    @Test
    fun retryDelayIsBoundedWhileHoldingAClaim() {
        assertEquals(listOf(2000L, 4000L, 8000L, 16000L, 30000L, 30000L),
            (1..6).map { DmHostTunnel.reconnectDelay(it, false, 1.0) })
        assertEquals(5000L, DmHostTunnel.reconnectDelay(10, true, 1.0))
    }

    @Test
    fun aHostRefusedOnReconnectingIsToldTheRoomWasTakenOver(): Unit {
        for (failure in listOf(TerminalFailure.Busy, TerminalFailure.ClaimRefused, TerminalFailure.NotOwner)) {
            assertEquals(TerminalFailure.TakenOver, DmHostTunnel.afterRefusal(failure, wasReady = true), failure.name)
        }
    }

    @Test
    fun aFirstRegistrationKeepsTheGatewaysAnswer(): Unit {
        for (failure in TerminalFailure.entries) {
            assertEquals(failure, DmHostTunnel.afterRefusal(failure, wasReady = false), failure.name)
        }
    }

    @Test
    fun accountAndGatewayFailuresAreNotATakeover(): Unit {
        for (failure in listOf(TerminalFailure.HostNotFound, TerminalFailure.NoPort, TerminalFailure.TicketRefused, TerminalFailure.LoginExpired)) {
            assertEquals(failure, DmHostTunnel.afterRefusal(failure, wasReady = true), failure.name)
        }
    }
}
