package calebxzau.rdi.mc.client.dm

import io.netty.channel.ChannelException
import io.netty.channel.ConnectTimeoutException
import io.netty.handler.timeout.ReadTimeoutException
import java.io.IOException
import java.net.SocketException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.nio.channels.ClosedChannelException
import java.nio.channels.UnresolvedAddressException
import java.util.concurrent.CompletionException
import java.util.concurrent.ExecutionException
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
            state.set(State.Finished)
        }
    }

    // ConnectScreen.tick can see a closed socket before Netty delivers channelInactive.
    fun networkFailure(channelClosed: Boolean = false): Boolean = when (state.get()) {
        State.Waiting -> channelClosed
        State.Failed -> true
        State.Finished -> false
    }

    companion object {
        private const val MAX_CAUSE_DEPTH = 8

        @JvmStatic
        fun isNetworkError(error: Throwable?): Boolean {
            var current = error
            repeat(MAX_CAUSE_DEPTH) {
                val cause = current ?: return false
                when (cause) {
                    is SocketException, is SocketTimeoutException, is UnknownHostException,
                    is UnresolvedAddressException, is ClosedChannelException, is ConnectTimeoutException,
                    is ReadTimeoutException -> return true
                    is CompletionException, is ExecutionException, is ChannelException -> Unit
                    else -> if (cause.javaClass != RuntimeException::class.java &&
                        cause.javaClass != IOException::class.java) return false
                }
                current = cause.cause
            }
            return false
        }
    }
}

interface DmConnectAttempt {
    fun networkFailure(channelClosed: Boolean): Boolean
}

interface DmConnectScreenAttempt {
    fun networkFailure(dnsFailure: Boolean): Boolean
}

interface DmJoinResolution {
    var dnsFailure: Boolean
}
