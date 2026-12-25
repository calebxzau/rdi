package calebxzau.rdi.mc.client.dm

import org.slf4j.LoggerFactory
import java.io.DataInputStream
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

private const val MAX_TICKET_REFUSALS = 3
/** The gateway pings every 5s and drops a host after 20s of silence; the host gives up on the gateway as fast. */
private const val CONTROL_SILENCE_MILLIS = 20_000L

class DmHostTunnel internal constructor(
    private val base: () -> calebxzau.rdi.mc.client.dm.v3.Version,
    private val endpoint: DmEndpoint,
    private val hostId: UUID,
    private val targetPort: Int,
    private val listener: Listener,
    /** The takeover claim to register with. The master drops it once hosting starts, so reconnects go without it. */
    private var claimId: UUID? = null,
    private val tickets: DmTicketSource = DmTickets,
    private val direct: DmEndpoint = endpoint,
) {
    interface Listener {
        fun onReady(session: UUID, gamePort: Int)
        fun onRetry(attempt: Int, reason: String)
        fun onTerminal(failure: TerminalFailure)
    }

    enum class TerminalFailure(val message: String) {
        Internal("无法重新连接房间，请重新打开房间"),
        HostNotFound("房间不存在"),
        Busy("房间正在使用"),
        NoPort("当前开放的房间太多，请稍后再试"),
        ClaimRefused("接管资格已失效，或其他玩家正在接管这个房间"),
        TicketRefused("账号验证失败，请重启RDI启动器后再试"),
        LoginExpired("登录已过期，请重启RDI启动器后再试"),
        VersionOutdated("房间存档已更新，请退出后重新打开房间"),
        NotOwner("房间已由其他玩家接管，请通过「加入房间」进入"),
        TakenOver("房间已由其他玩家接管，你断线后的改动不会进入房间。请保存并退出，再通过「加入房间」进入"),
    }

    private class TerminalException(val failure: TerminalFailure) : IOException(failure.message)

    private var ticketRefusals = 0
    /** Set once the gateway accepted this host; see [afterRefusal]. */
    @Volatile private var wasReady = false

    private val logger = LoggerFactory.getLogger(DmHostTunnel::class.java)
    private val closed = AtomicBoolean(false)
    private val supervisorExecutor = newVirtualExecutor("rdi-dm-supervisor")
    private val supervisorFuture = AtomicReferenceFuture()
    private val currentAttempt = AtomicReference<Attempt?>()
    private val lifecycleLock = Any()

    fun start() {
        synchronized(lifecycleLock) {
            check(!closed.get() && supervisorFuture.value == null) { "DM隧道已启动或关闭" }
            supervisorFuture.value = supervisorExecutor.submit {
                try {
                    supervise()
                } catch (error: Throwable) {
                    if (!closed.get()) {
                        logger.error("DM tunnel failed for host {}", hostId, error)
                        runCatching { listener.onTerminal(TerminalFailure.Internal) }
                            .onFailure { logger.error("DM terminal callback failed for host {}", hostId, it) }
                    }
                } finally {
                    supervisorExecutor.shutdown()
                }
            }
        }
    }

    /** A queued ready callback can run after the connection that produced it has ended. */
    internal fun isReady(session: UUID): Boolean =
        currentAttempt.get()?.let { it.isOpen() && it.session == session } == true

    fun close() {
        val attempt = synchronized(lifecycleLock) {
            if (!closed.compareAndSet(false, true)) return
            currentAttempt.getAndSet(null)
        }
        attempt?.close()
        supervisorFuture.value?.cancel(true)
        supervisorExecutor.shutdownNow()
    }

    private fun supervise() {
        var retry = 0
        var route = endpoint
        while (!closed.get()) {
            val attempt = Attempt(route)
            var installed = false
            synchronized(lifecycleLock) {
                if (!closed.get()) {
                    currentAttempt.set(attempt)
                    installed = true
                }
            }
            if (!installed) {
                attempt.close()
                break
            }
            try {
                runAttempt(attempt)
                retry = 0
            } catch (error: Throwable) {
                if (!closed.get()) {
                    if (error is TerminalException) {
                        listener.onTerminal(afterRefusal(error.failure, wasReady))
                        break
                    }
                    val temporary = error is DmHttpStatusException &&
                        (error.status == 408 || error.status == 429 || error.status in 500..599)
                    if (error !is IOException && !temporary) throw error
                    if (attempt.controlSocket != null && error is IOException && direct != endpoint) {
                        route = if (route == endpoint) direct else endpoint
                    }
                    retry = if (attempt.session != null) 1 else retry + 1
                    logger.warn("DM host connection failed for host {} (attempt {})", hostId, retry, error)
                    listener.onRetry(retry, error.message ?: error.javaClass.simpleName)
                } else {
                    logger.debug("DM host connection closed for host {}", hostId, error)
                }
            } finally {
                currentAttempt.compareAndSet(attempt, null)
                attempt.close()
            }
            if (closed.get()) break
            try {
                Thread.sleep(reconnectDelay(retry, claimId != null))
            } catch (error: InterruptedException) {
                Thread.currentThread().interrupt()
                if (!closed.get()) throw error
                break
            }
        }
    }

    private fun runAttempt(attempt: Attempt) {
        // Fetched for every attempt: a reconnect may come long after the last ticket ran out.
        val ticket = tickets.tunnelTicket(hostId).getOrElse { error ->
            if (error is DmLoginExpiredException) throw TerminalException(TerminalFailure.LoginExpired)
            throw IOException("暂时无法验证账号", error)
        }
        val opened = base()
        attempt.startWatchdog()
        val control = attempt.newSocket()
        attempt.controlSocket = control
        attempt.withSetupDeadline(control) {
            control.connect(InetSocketAddress(attempt.route.host, attempt.route.port), 5000)
        }
        if (!attempt.isOpen()) throw IOException("DM attempt closed while connecting")
        control.tcpNoDelay = true
        control.soTimeout = 5000
        val output = control.getOutputStream()
        val input = DataInputStream(control.getInputStream())
        attempt.withSetupDeadline(control) { DmProtocol.writeRegister(output, hostId, ticket, opened, claimId) }
        val reply = attempt.withSetupDeadline(control) { DmProtocol.readRegistrationReply(input) }
        when (reply) {
            is DmProtocol.RegistrationReply.Ready -> {
                attempt.session = reply.session
                claimId = null
                ticketRefusals = 0
                wasReady = true
                control.soTimeout = CONTROL_SILENCE_MILLIS.toInt()
                attempt.lastControlActivity.set(System.nanoTime())
                try {
                    listener.onReady(reply.session, reply.gamePort)
                } catch (error: Throwable) {
                    throw IllegalStateException("DM上线回调失败", error)
                }
            }
            DmProtocol.RegistrationReply.Busy -> throw TerminalException(TerminalFailure.Busy)
            DmProtocol.RegistrationReply.NoPort -> throw TerminalException(TerminalFailure.NoPort)
            DmProtocol.RegistrationReply.HostNotFound -> throw TerminalException(TerminalFailure.HostNotFound)
            DmProtocol.RegistrationReply.ClaimRefused -> throw TerminalException(TerminalFailure.ClaimRefused)
            DmProtocol.RegistrationReply.VersionOutdated -> throw TerminalException(TerminalFailure.VersionOutdated)
            DmProtocol.RegistrationReply.NotOwner -> throw TerminalException(TerminalFailure.NotOwner)
            DmProtocol.RegistrationReply.TicketRefused -> {
                // A ticket can run out on the way; a new one that is refused too will not get better.
                if (++ticketRefusals >= MAX_TICKET_REFUSALS) throw TerminalException(TerminalFailure.TicketRefused)
                throw IOException("DM票据被拒绝")
            }
            DmProtocol.RegistrationReply.MasterUnavailable -> throw IOException("DM主服务暂时不可用")
        }
        attempt.startWriter(control, output)
        while (!closed.get() && attempt.isOpen()) {
            when (val message = DmProtocol.readControlMessage(input)) {
                is DmProtocol.ControlMessage.Open -> openVisitor(attempt, message.connection)
                DmProtocol.ControlMessage.Ping -> attempt.enqueue(Control.Pong)
            }
            attempt.lastControlActivity.set(System.nanoTime())
        }
        if (!closed.get()) throw IOException("DM控制连接已关闭")
    }

    private fun openVisitor(attempt: Attempt, connection: Long) {
        if (!attempt.slots.tryAcquire()) {
            attempt.enqueueFailed(connection)
            return
        }
        try {
            attempt.executor.submit {
                try {
                    bridgeVisitor(attempt, connection)
                } finally {
                    attempt.slots.release()
                }
            }
        } catch (error: RuntimeException) {
            attempt.slots.release()
            attempt.enqueueFailed(connection)
            logger.debug("DM visitor {} could not be scheduled for host {}", connection, hostId, error)
        }
    }

    private fun bridgeVisitor(attempt: Attempt, connection: Long) {
        var local: Socket? = null
        var data: Socket? = null
        var attached = false
        val started = System.nanoTime()
        try {
            local = attempt.newSocket()
            attempt.withSetupDeadline(local) {
                local.connect(InetSocketAddress("127.0.0.1", targetPort), 5000)
            }
            if (!attempt.isOpen()) throw IOException("DM attempt closed while connecting to IGS")
            local.tcpNoDelay = true
            data = attempt.newSocket()
            attempt.withSetupDeadline(data) {
                data.connect(InetSocketAddress(attempt.route.host, attempt.route.port), 5000)
            }
            if (!attempt.isOpen()) throw IOException("DM attempt closed while connecting data tunnel")
            data.tcpNoDelay = true
            val session = attempt.session ?: error("DM session is not ready")
            attempt.withSetupDeadline(data) { DmProtocol.writeAttach(data.getOutputStream(), session, connection) }
            attached = true
            local.soTimeout = 0
            data.soTimeout = 0
            val bytes = relay(attempt, local, data)
            logger.debug(
                "DM visitor {} ended for host {}: to gateway={} bytes, to IGS={} bytes, elapsed={}ms",
                connection, hostId, bytes.first, bytes.second,
                TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - started),
            )
        } catch (error: Throwable) {
            if (!attempt.isOpen()) {
                logger.debug("DM visitor {} cancelled for host {}", connection, hostId)
            } else {
                logger.debug("DM visitor {} failed for host {}", connection, hostId, error)
                if (!attached) attempt.enqueueFailed(connection)
            }
        } finally {
            closePair(local, data)
            attempt.remove(local)
            attempt.remove(data)
        }
    }

    private fun relay(attempt: Attempt, left: Socket, right: Socket): Pair<Long, Long> {
        val pairClosed = AtomicBoolean(false)
        fun closeBoth() {
            if (pairClosed.compareAndSet(false, true)) {
                closeQuietly(left)
                closeQuietly(right)
            }
        }
        val leftToRight = attempt.executor.submit<Long> { pump(left, right, ::closeBoth) }
        var rightToLeft: Future<Long>? = null
        try {
            val reverse = attempt.executor.submit<Long> { pump(right, left, ::closeBoth) }
            rightToLeft = reverse
            return leftToRight.get() to reverse.get()
        } catch (error: InterruptedException) {
            Thread.currentThread().interrupt()
            closeBoth()
            throw IOException("DM relay interrupted", error)
        } catch (error: java.util.concurrent.ExecutionException) {
            closeBoth()
            val cause = error.cause
            when (cause) {
                is RuntimeException -> throw cause
                is Error -> throw cause
                else -> throw IOException("DM relay failed", cause)
            }
        } finally {
            closeBoth()
            leftToRight.cancel(true)
            rightToLeft?.cancel(true)
        }
    }

    private fun pump(from: Socket, to: Socket, closeBoth: () -> Unit): Long {
        try {
            val input = from.getInputStream()
            val output = to.getOutputStream()
            val buffer = ByteArray(8192)
            var total = 0L
            while (true) {
                val count = input.read(buffer)
                if (count < 0) break
                if (count > 0) {
                    output.write(buffer, 0, count)
                    total += count
                }
            }
            to.shutdownOutput()
            return total
        } catch (error: Throwable) {
            closeBoth()
            throw error
        }
    }

    private inner class Attempt(val route: DmEndpoint) {
        private val lock = Any()
        private val open = AtomicBoolean(true)
        private val sockets = ConcurrentHashMap.newKeySet<Socket>()
        private val writeDeadlines = ConcurrentHashMap<Socket, AtomicLong>()
        val executor: ExecutorService = newVirtualExecutor("rdi-dm-attempt")
        val slots = Semaphore(128)
        val queue = ArrayBlockingQueue<Control>(128)
        val lastControlActivity = AtomicLong(System.nanoTime())
        @Volatile var session: UUID? = null
        @Volatile var controlSocket: Socket? = null
        private var writer: Future<*>? = null
        private var watchdog: Future<*>? = null

        fun isOpen(): Boolean = open.get() && !closed.get()

        fun newSocket(): Socket {
            val socket = Socket()
            synchronized(lock) {
                if (!isOpen()) {
                    closeQuietly(socket)
                    throw IOException("DM attempt is closed")
                }
                sockets.add(socket)
                writeDeadlines[socket] = AtomicLong(0L)
            }
            return socket
        }

        fun remove(socket: Socket?) {
            if (socket != null) {
                sockets.remove(socket)
                writeDeadlines.remove(socket)
            }
        }

        fun startWriter(control: Socket, output: java.io.OutputStream) {
            writer = executor.submit {
                try {
                    while (open.get()) {
                        when (val message = queue.take()) {
                            Control.Pong -> withSetupDeadline(control) { DmProtocol.writePong(output) }
                            is Control.Failed -> withSetupDeadline(control) { DmProtocol.writeFailed(output, message.connection) }
                            Control.Stop -> return@submit
                        }
                    }
                } catch (error: Throwable) {
                    if (isOpen()) {
                        logger.warn("DM control writer failed for host {}", hostId, error)
                        close()
                    }
                }
            }
        }

        fun startWatchdog() {
            watchdog = executor.submit {
                try {
                    while (open.get()) {
                        Thread.sleep(1000)
                        val now = System.nanoTime()
                        val expired = writeDeadlines.entries.mapNotNull { (socket, deadline) ->
                            val value = deadline.get()
                            if (value != 0L && now >= value && deadline.compareAndSet(value, 0L)) socket else null
                        }
                        val controlExpired = expired.any { it === controlSocket }
                        expired.filter { it !== controlSocket }.forEach {
                            remove(it)
                            closeQuietly(it)
                        }
                        if (controlExpired || now - lastControlActivity.get() > TimeUnit.MILLISECONDS.toNanos(CONTROL_SILENCE_MILLIS)) {
                            logger.warn("DM control deadline expired for host {}", hostId)
                            close()
                            return@submit
                        }
                    }
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                }
            }
        }

        fun enqueue(message: Control) {
            if (!isOpen()) return
            if (!queue.offer(message)) {
                logger.warn("DM control queue full for host {}", hostId)
                close()
            }
        }

        fun enqueueFailed(connection: Long) = enqueue(Control.Failed(connection))

        fun <T> withSetupDeadline(socket: Socket, action: () -> T): T {
            val deadline = writeDeadlines[socket] ?: throw IOException("DM socket is not tracked")
            deadline.set(System.nanoTime() + TimeUnit.SECONDS.toNanos(5))
            return try {
                action()
            } finally {
                deadline.set(0L)
            }
        }

        fun close() {
            if (!open.compareAndSet(true, false)) return
            synchronized(lock) {
                sockets.toList().forEach(::closeQuietly)
                sockets.clear()
                writeDeadlines.clear()
            }
            queue.offer(Control.Stop)
            executor.shutdownNow()
        }
    }

    private sealed interface Control {
        data object Pong : Control
        data class Failed(val connection: Long) : Control
        data object Stop : Control
    }

    private class AtomicReferenceFuture {
        @Volatile var value: Future<*>? = null
    }

    companion object {
        internal fun reconnectDelay(attempt: Int, claiming: Boolean, jitter: Double = kotlin.random.Random.nextDouble(0.9, 1.1)): Long {
            val cap = if (claiming) 5_000L else 30_000L
            val base = 2_000L shl (attempt - 1).coerceIn(0, 4)
            return (base * jitter).toLong().coerceAtMost(cap)
        }

        private val ROOM_REFUSALS = setOf(TerminalFailure.Busy, TerminalFailure.ClaimRefused, TerminalFailure.NotOwner)

        /**
         * A host the gateway accepted before is refused on reconnecting only because someone else
         * hosts the room now, or is taking it over (the gateway answers Busy for a room it already
         * has a host for, before asking the master); its player is told so, not that the room is busy.
         */
        internal fun afterRefusal(failure: TerminalFailure, wasReady: Boolean): TerminalFailure =
            if (wasReady && failure in ROOM_REFUSALS) TerminalFailure.TakenOver else failure

        private fun newVirtualExecutor(name: String): ExecutorService =
            Executors.newThreadPerTaskExecutor(Thread.ofVirtual().name(name + "-", 0).factory())

        private fun closePair(left: Socket?, right: Socket?) {
            closeQuietly(left)
            closeQuietly(right)
        }

        private fun closeQuietly(socket: Socket?) {
            try {
                socket?.close()
            } catch (_: IOException) {
            }
        }
    }
}
