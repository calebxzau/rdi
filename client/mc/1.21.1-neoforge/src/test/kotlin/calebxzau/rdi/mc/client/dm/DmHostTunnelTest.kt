package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.DmHostTunnel.TerminalFailure
import kotlin.test.Test
import kotlin.test.assertEquals

class DmHostTunnelTest {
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
