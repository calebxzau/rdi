package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.DmHostTunnel.TerminalFailure
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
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

    @Test
    fun unexpectedBackgroundFailureEndsTheTunnelInsteadOfSilentlyLosingTheSupervisor() {
        val terminal = CompletableFuture<TerminalFailure>()
        val tunnel = DmHostTunnel(
            base = { error("bad local metadata") },
            endpoint = DmEndpoint.parse("127.0.0.1:1").getOrThrow(),
            hostId = newCycle(),
            targetPort = 25565,
            tickets = DmTicketClient({ _, _ -> Result.success("test") }),
            listener = object : DmHostTunnel.Listener {
                override fun onReady(session: UUID, gamePort: Int) = error("unexpected ready")
                override fun onRetry(attempt: Int, reason: String) = error("unexpected retry")
                override fun onTerminal(failure: TerminalFailure) {
                    terminal.complete(failure)
                }
            },
        )
        try {
            tunnel.start()
            assertEquals(TerminalFailure.Internal, terminal.get(5, TimeUnit.SECONDS))
        } finally {
            tunnel.close()
        }
    }
}
