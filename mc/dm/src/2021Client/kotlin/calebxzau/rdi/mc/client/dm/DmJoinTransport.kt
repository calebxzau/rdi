package calebxzau.rdi.mc.client.dm

import io.netty.channel.ConnectTimeoutException
import io.netty.handler.timeout.ReadTimeoutException
import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.channels.ClosedChannelException
import java.util.concurrent.atomic.AtomicReference

/** A server packet or a local disconnect ends the retry window for this connection. */
class DmJoinTransport {
    private enum class State { Waiting, Failed, Finished }
    private val state = AtomicReference(State.Waiting)

    fun receivedPacket() {
        if (state.get() != State.Finished) state.set(State.Finished)
    }

    fun disconnect() {
        state.compareAndSet(State.Waiting, State.Finished)
    }

    fun failed(error: Throwable?) {
        if (error == null || isNetworkError(error)) {
            state.compareAndSet(State.Waiting, State.Failed)
        } else {
            disconnect()
        }
    }

    fun networkFailure(): Boolean = state.get() == State.Failed

    companion object {
        @JvmStatic
        fun isNetworkError(error: Throwable?): Boolean =
            error is SocketException || error is SocketTimeoutException || error is ClosedChannelException ||
                error is ConnectTimeoutException || error is ReadTimeoutException
    }
}

interface DmConnectAttempt {
    fun networkFailure(): Boolean
}
