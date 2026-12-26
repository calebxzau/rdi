package calebxzau.rdi.mc.ipc;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.time.Duration;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.Function;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.Packet.*;
import static java.util.concurrent.TimeUnit.NANOSECONDS;

/** One game session. Socket I/O and business callbacks run off the game thread. */
public final class IpcClient implements AutoCloseable {
    private static final System.Logger LOG = System.getLogger(IpcClient.class.getName());
    private static final int MAX_TERMINATED = 1024;

    public enum Health { CONNECTED, UNRESPONSIVE, DISCONNECTED }

    public sealed interface Reply {
        record Success(IpcMeta.Codec codec, byte[] body) implements Reply {}
        record Error(String code, String message) implements Reply {}
    }

    public interface Handler {
        CompletableFuture<Reply> onRequest(RpcReq request);
        default void onEvent(Event event) {}
        default void onHealth(Health health) {}
        default void onLauncherExit() {}
    }

    private final class Call extends CompletableFuture<Reply> {
        final int id;
        ScheduledFuture<?> timeout;

        Call(int id) {
            this.id = id;
        }

        @Override
        public boolean cancel(boolean mayInterruptIfRunning) {
            if (!stopCall(this)) {
                return isCancelled();
            }
            return super.cancel(mayInterruptIfRunning);
        }
    }

    private static final class Incoming {
        CompletableFuture<Reply> result;
    }

    private final Socket socket = new Socket();
    private final Handler handler;
    private final ParentProcessGuard guard;
    private final ScheduledThreadPoolExecutor timers = new ScheduledThreadPoolExecutor(
            1, Thread.ofVirtual().name("rdi-ipc-timer").factory());
    private final ThreadPoolExecutor notifications = new ThreadPoolExecutor(
            0, 1, 1, TimeUnit.SECONDS, new ArrayBlockingQueue<>(256),
            Thread.ofVirtual().name("rdi-ipc-events").factory());
    private final Duration pingInterval;
    private final Duration pongTimeout;
    private Set<String> features;
    private volatile Health health = Health.DISCONNECTED;

    // The client monitor protects the queues, request tables, and heartbeat state.
    private final Outbox outbox = new Outbox();
    private final ChunkAssembler assembler = new ChunkAssembler();
    private final Map<Integer, Call> calls = new HashMap<>();
    private final Map<Integer, Incoming> incoming = new HashMap<>();
    private final LinkedHashSet<Integer> terminated = new LinkedHashSet<>();
    private int nextId = 2;
    private long nonce;
    private boolean awaitingPong;
    private boolean healthNotificationPending;
    private Outbox.Frame writing;
    private volatile boolean closed;

    private IpcClient(Handler handler, long pid, long startedAt, Duration pingInterval, Duration pongTimeout) {
        this.handler = handler;
        this.guard = new ParentProcessGuard(pid, startedAt, handler::onLauncherExit);
        this.pingInterval = pingInterval;
        this.pongTimeout = pongTimeout;
        timers.setRemoveOnCancelPolicy(true);
    }

    public static CompletableFuture<IpcClient> connect(String helloJson, Function<String, Set<String>> features,
                                                       Handler handler) {
        try {
            int port = Integer.parseInt(System.getProperty("rdi.ipc.port"));
            long pid = Long.parseLong(System.getProperty("rdi.ipc.launcherPid"));
            long startedAt = Long.parseLong(System.getProperty("rdi.ipc.launcherStartedAt"));
            return connect(helloJson, features, handler, port, pid, startedAt, PING_INTERVAL, PONG_TIMEOUT);
        } catch (IllegalArgumentException error) {
            return CompletableFuture.failedFuture(error);
        }
    }

    static CompletableFuture<IpcClient> connect(String helloJson, Function<String, Set<String>> features,
                                                Handler handler, int port, long pid, long startedAt,
                                                Duration pingInterval, Duration pongTimeout) {
        if (port < 1 || port > 65535 || pid <= 0 || startedAt <= 0) {
            return CompletableFuture.failedFuture(new IOException("Invalid IPC launch properties"));
        }
        var client = new IpcClient(handler, pid, startedAt, pingInterval, pongTimeout);
        var connected = new CompletableFuture<IpcClient>();
        connected.whenComplete((value, error) -> {
            if (connected.isCancelled()) {
                client.close();
            }
        });
        Thread.startVirtualThread(() -> {
            try {
                client.guard.watch();
                client.handshake(port, helloJson, features);
                connected.complete(client);
            } catch (IOException | RuntimeException error) {
                client.disconnect(error);
                connected.completeExceptionally(error);
            }
        });
        return connected;
    }

    private void handshake(int port, String helloJson, Function<String, Set<String>> parseFeatures) throws IOException {
        socket.setTcpNoDelay(true);
        socket.connect(new InetSocketAddress("127.0.0.1", port), (int) HANDSHAKE_TIMEOUT.toMillis());
        ScheduledFuture<?> deadline = timers.schedule(
                () -> disconnect(new TimeoutException("IPC handshake timed out")), HANDSHAKE_TIMEOUT.toNanos(), NANOSECONDS);
        var input = new BufferedInputStream(socket.getInputStream());
        var output = new BufferedOutputStream(socket.getOutputStream());
        FrameCodec.write(output, new Hello(PROTOCOL_VERSION, helloJson));
        output.flush();
        if (!(FrameCodec.read(input) instanceof Hello hello) || hello.version() != PROTOCOL_VERSION) {
            throw new IOException("Expected IPC v1 Hello");
        }
        features = Set.copyOf(parseFeatures.apply(hello.json()));
        synchronized (this) {
            if (closed || !deadline.cancel(false)) {
                throw new IOException("IPC handshake expired");
            }
            setHealth(Health.CONNECTED);
            timers.scheduleAtFixedRate(this::ping, pingInterval.toNanos(), pingInterval.toNanos(), NANOSECONDS);
            timers.scheduleAtFixedRate(this::expireAssemblies, 1, 1, TimeUnit.SECONDS);
        }
        if (java.io.File.separatorChar == '\\') {
            // On Windows a large duplex transfer can strand the virtual writer in WEPoll.
            Thread.ofPlatform().daemon(true).name("rdi-ipc-writer").start(() -> writeLoop(output));
        } else {
            Thread.startVirtualThread(() -> writeLoop(output));
        }
        Thread.startVirtualThread(() -> readLoop(input));
    }

    public Set<String> features() {
        return features;
    }

    public Health health() {
        return health;
    }

    public CompletableFuture<Reply> call(String method, IpcMeta.Codec codec, byte[] body, Duration timeout) {
        long delay = timeout.toNanos();
        if (delay <= 0) {
            return CompletableFuture.failedFuture(new TimeoutException("IPC request deadline expired"));
        }
        if (body.length > MAX_MESSAGE_BYTES) {
            return CompletableFuture.completedFuture(new Reply.Error("PAYLOAD_TOO_LARGE", "IPC message too large"));
        }
        try {
            FrameCodec.name(method);
            IpcMeta.validateBody(codec, body);
        } catch (IOException error) {
            return CompletableFuture.failedFuture(error);
        }
        synchronized (this) {
            if (!available(method)) {
                return CompletableFuture.failedFuture(new IOException("IPC unavailable"));
            }
            if (calls.size() >= MAX_INFLIGHT_PER_DIR) {
                return CompletableFuture.completedFuture(new Reply.Error("BUSY", "Too many IPC requests"));
            }
            int id = nextRequestId();
            var request = new RpcReq(id, new IpcMeta(codec, false), method, body);
            if (!offer(request, null, critical(method))) {
                return CompletableFuture.completedFuture(new Reply.Error("BUSY", "IPC queue full"));
            }
            var call = new Call(id);
            calls.put(id, call);
            call.timeout = timers.schedule(() -> {
                if (stopCall(call)) {
                    Thread.startVirtualThread(() -> call.completeExceptionally(new TimeoutException("IPC request timed out")));
                }
            }, delay, NANOSECONDS);
            return call;
        }
    }

    private int nextRequestId() {
        int id;
        do {
            id = nextId;
            nextId += 2;
        } while (id == 0 || calls.containsKey(id) || terminated.contains(id));
        return id;
    }

    private synchronized boolean stopCall(Call call) {
        if (closed || !calls.remove(call.id, call)) {
            return false;
        }
        if (!finishCall(call)) {
            offerControl(new Cancel(call.id));
        }
        return true;
    }

    private boolean finishCall(Call call) {
        call.timeout.cancel(false);
        remember(call.id);
        assembler.discard(call.id);
        return outbox.remove(call.id);
    }

    private void remember(int id) {
        terminated.add(id);
        if (terminated.size() > MAX_TERMINATED) {
            terminated.removeFirst();
        }
    }

    private static boolean critical(String name) {
        return name.equals("lifecycle.shutdown") || name.equals("lifecycle.shutdown_progress");
    }

    private boolean available(String name) {
        return health == Health.CONNECTED || (health == Health.UNRESPONSIVE && critical(name));
    }

    public boolean emit(String topic, IpcMeta.Codec codec, byte[] body) {
        try {
            return enqueueEvent(topic, codec, body, null);
        } catch (IOException error) {
            LOG.log(System.Logger.Level.WARNING, "Invalid IPC event", error);
            return false;
        }
    }

    public CompletableFuture<Void> emitAndFlush(String topic, IpcMeta.Codec codec, byte[] body) {
        var receipt = new CompletableFuture<Void>();
        try {
            if (!enqueueEvent(topic, codec, body, receipt)) {
                receipt.completeExceptionally(new IOException("IPC event unavailable"));
            }
        } catch (IOException error) {
            receipt.completeExceptionally(error);
        }
        return receipt;
    }

    private boolean enqueueEvent(String topic, IpcMeta.Codec codec, byte[] body, CompletableFuture<Void> receipt)
            throws IOException {
        var event = new Event(new IpcMeta(codec, false), topic, body);
        FrameCodec.validateEvent(event);
        synchronized (this) {
            return available(topic) && offer(event, receipt, receipt != null || critical(topic));
        }
    }

    private boolean offer(Packet packet, CompletableFuture<Void> receipt, boolean control) {
        if (closed || !outbox.offer(packet, receipt, control)) {
            return false;
        }
        notifyAll();
        return true;
    }

    private void offerControl(Packet packet) {
        if (!offer(packet, null, true) && !closed) {
            Thread.startVirtualThread(() -> disconnect(new IOException("IPC control queue exhausted")));
        }
    }

    private synchronized Outbox.Frame take() throws InterruptedException {
        while (!closed && outbox.isEmpty()) {
            wait();
        }
        if (closed) {
            return null;
        }
        writing = outbox.pop();
        return writing;
    }

    private void writeLoop(OutputStream output) {
        try {
            Outbox.Frame item;
            while ((item = take()) != null) {
                FrameCodec.write(output, item.packet());
                output.flush();
                synchronized (this) {
                    if (closed) {
                        return;
                    }
                    writing = null;
                    switch (item.packet()) {
                        case RpcResp resp when !resp.meta().more() -> finishIncoming(resp.reqId());
                        case RpcErr err -> finishIncoming(err.reqId());
                        case Chunk chunk when !chunk.more() && (chunk.reqId() & 1) != 0 -> finishIncoming(chunk.reqId());
                        default -> {}
                    }
                }
                if (item.receipt() != null) {
                    var receipt = item.receipt();
                    Thread.startVirtualThread(() -> receipt.complete(null));
                }
            }
        } catch (IOException | InterruptedException | RuntimeException error) {
            disconnect(error);
        }
    }

    private void readLoop(InputStream input) {
        try {
            while (!closed) {
                Packet packet = FrameCodec.read(input);
                if (packet instanceof Chunk chunk) {
                    receiveChunk(chunk);
                } else {
                    receive(packet);
                }
            }
        } catch (IOException | RuntimeException error) {
            disconnect(error);
        }
    }

    private synchronized void receive(Packet packet) throws IOException {
        if (closed) {
            return;
        }
        switch (packet) {
            case Hello ignored -> throw new IOException("Unexpected second IPC Hello");
            case Ping ping -> offerControl(new Pong(ping.nonce()));
            case Pong pong -> {
                if (awaitingPong && pong.nonce() == nonce) {
                    awaitingPong = false;
                    setHealth(Health.CONNECTED);
                }
            }
            case RpcReq req -> receiveRequest(req);
            case RpcResp resp -> receiveResponse(resp);
            case RpcErr err -> completeCall(err.reqId(), new Reply.Error(err.code(), err.message()));
            case Cancel cancel -> cancelIncoming(cancel.reqId());
            case Event event -> {
                if (available(event.topic()) && notifications.getQueue().remainingCapacity() > 2) {
                    notifications.execute(() -> handler.onEvent(event));
                }
            }
            case Chunk ignored -> throw new IOException("Unexpected IPC chunk dispatch");
        }
    }

    private void receiveResponse(RpcResp resp) throws IOException {
        int id = resp.reqId();
        if (terminated.contains(id)) {
            return;
        }
        if (!calls.containsKey(id) || assembler.contains(id)) {
            throw new IOException("Unexpected IPC response ID");
        }
        outbox.remove(id);
        if (resp.meta().more()) {
            begin(id, null, resp.meta().codec(), resp.body());
        } else {
            completeCall(id, new Reply.Success(resp.meta().codec(), resp.body()));
        }
    }

    private void begin(int id, String method, IpcMeta.Codec codec, byte[] first) throws IOException {
        try {
            assembler.begin(id, method, codec, first);
        } catch (ChunkAssembler.Busy error) {
            rejectAssembly(id, "BUSY");
        }
    }

    private void receiveChunk(Chunk chunk) throws IOException {
        int id = chunk.reqId();
        ChunkAssembler.Partial partial;
        synchronized (this) {
            if (closed || terminated.contains(id)) {
                return;
            }
            try {
                partial = assembler.append(chunk);
            } catch (ChunkAssembler.Busy error) {
                rejectAssembly(id, "BUSY");
                return;
            }
        }
        if (partial == null) {
            return;
        }
        Packet packet = partial.complete();
        synchronized (this) {
            if (closed || terminated.contains(id)) {
                return;
            }
            switch (packet) {
                case RpcReq req -> dispatchAsync(req, incoming.get(id));
                case RpcResp resp -> completeCall(id, new Reply.Success(resp.meta().codec(), resp.body()));
                default -> throw new IOException("Unexpected reassembled IPC packet");
            }
        }
    }

    private synchronized void expireAssemblies() {
        if (!closed) {
            for (int id : assembler.expired(System.nanoTime())) {
                rejectAssembly(id, "TIMEOUT");
            }
        }
    }

    private void rejectAssembly(int id, String code) {
        if ((id & 1) == 1) {
            finishIncoming(id);
            offerControl(new RpcErr(id, code, "IPC reassembly failed"));
        } else {
            Call call = calls.remove(id);
            finishCall(call);
            offerControl(new Cancel(id));
            Thread.startVirtualThread(() -> call.complete(new Reply.Error(code, "IPC reassembly failed")));
        }
    }

    private void completeCall(int id, Reply reply) throws IOException {
        Call call = calls.remove(id);
        if (call == null) {
            if (!terminated.contains(id)) {
                throw new IOException("Unexpected IPC response ID");
            }
            return;
        }
        finishCall(call);
        Thread.startVirtualThread(() -> call.complete(reply));
    }

    private void receiveRequest(RpcReq req) throws IOException {
        int id = req.reqId();
        if ((id & 1) == 0 || incoming.containsKey(id) || terminated.contains(id)) {
            throw new IOException("Invalid or duplicate IPC request ID");
        }
        if (incoming.size() >= MAX_INFLIGHT_PER_DIR || !available(req.method())) {
            remember(id);
            offerControl(new RpcErr(id, "BUSY", "IPC unavailable"));
            return;
        }
        var entry = new Incoming();
        incoming.put(id, entry);
        if (req.meta().more()) {
            begin(id, req.method(), req.meta().codec(), req.body());
        } else {
            dispatchAsync(req, entry);
        }
    }

    private void dispatchAsync(RpcReq req, Incoming entry) {
        Thread.startVirtualThread(() -> dispatch(req, entry));
    }

    private void dispatch(RpcReq req, Incoming entry) {
        synchronized (this) {
            if (closed || incoming.get(req.reqId()) != entry) {
                return;
            }
        }
        CompletableFuture<Reply> result;
        try {
            result = Objects.requireNonNull(handler.onRequest(req));
        } catch (RuntimeException error) {
            result = CompletableFuture.failedFuture(error);
        }
        synchronized (this) {
            if (!closed && incoming.get(req.reqId()) == entry) {
                entry.result = result;
            }
        }
        if (entry.result == null) {
            result.cancel(true);
            return;
        }
        result.whenCompleteAsync((reply, error) -> reply(req, entry, reply, error), Thread::startVirtualThread);
    }

    private void reply(RpcReq req, Incoming entry, Reply reply, Throwable error) {
        int id = req.reqId();
        synchronized (this) {
            if (closed || incoming.get(id) != entry) {
                return;
            }
        }
        Packet packet;
        try {
            if (error != null) {
                throw new IOException("IPC request handler failed", error);
            }
            packet = switch (reply) {
                case Reply.Success success -> response(id, success);
                case Reply.Error failure -> {
                    var failurePacket = new RpcErr(id, failure.code(), failure.message());
                    FrameCodec.encode(failurePacket);
                    yield failurePacket;
                }
            };
        } catch (IOException | RuntimeException failure) {
            LOG.log(System.Logger.Level.ERROR, "IPC request handler failed", failure);
            packet = new RpcErr(id, "INTERNAL_ERROR", "IPC handler failed");
        }
        synchronized (this) {
            if (closed || incoming.get(id) != entry) {
                return;
            }
            entry.result = null;
            if (!offer(packet, null, critical(req.method()))) {
                offerControl(new RpcErr(id, "BUSY", "IPC response queue full"));
            }
        }
    }

    private static Packet response(int id, Reply.Success success) throws IOException {
        if (success.body().length > MAX_MESSAGE_BYTES) {
            return new RpcErr(id, "PAYLOAD_TOO_LARGE", "IPC response too large");
        }
        IpcMeta.validateBody(success.codec(), success.body());
        return new RpcResp(id, new IpcMeta(success.codec(), false), success.body());
    }

    private void finishIncoming(int id) {
        incoming.remove(id);
        assembler.discard(id);
        remember(id);
    }

    private void cancelIncoming(int id) throws IOException {
        if ((id & 1) == 0) {
            completeCall(id, new Reply.Error("CANCELLED", "IPC request cancelled"));
            return;
        }
        Incoming entry = incoming.remove(id);
        if (entry == null) {
            if (!terminated.contains(id)) {
                throw new IOException("Unknown IPC cancellation ID");
            }
            return;
        }
        remember(id);
        assembler.discard(id);
        outbox.remove(id);
        if (entry.result != null) {
            Thread.startVirtualThread(() -> entry.result.cancel(true));
        }
    }

    private synchronized void ping() {
        if (closed) {
            return;
        }
        if (!awaitingPong) {
            nonce++;
        }
        long sent = nonce;
        awaitingPong = true;
        offerControl(new Ping(sent));
        timers.schedule(() -> {
            synchronized (this) {
                if (!closed && awaitingPong && nonce == sent) {
                    setHealth(Health.UNRESPONSIVE);
                }
            }
        }, pongTimeout.toNanos(), NANOSECONDS);
    }

    private void setHealth(Health next) {
        if (health != next) {
            health = next;
            if (!healthNotificationPending) {
                healthNotificationPending = true;
                notifications.execute(this::sendHealth);
            }
        }
    }

    private void sendHealth() {
        Health next;
        synchronized (this) {
            healthNotificationPending = false;
            next = health;
        }
        handler.onHealth(next);
    }

    @Override
    public void close() {
        guard.close();
        disconnect(new IOException("IPC closed"));
    }

    private void disconnect(Throwable error) {
        synchronized (this) {
            if (closed) {
                return;
            }
            closed = true;
            setHealth(Health.DISCONNECTED);
            notifications.shutdown();
            timers.shutdownNow();
            notifyAll();
        }
        try {
            socket.close();
        } catch (IOException closeError) {
            error.addSuppressed(closeError);
        }
        LOG.log(error instanceof IOException && socket.isClosed() && !guard.isWatching()
                ? System.Logger.Level.DEBUG : System.Logger.Level.WARNING, "IPC disconnected", error);
        guard.recheck();
        for (Call call : calls.values()) {
            Thread.startVirtualThread(() -> call.completeExceptionally(error));
        }
        calls.clear();
        for (Incoming entry : incoming.values()) {
            if (entry.result != null) {
                var result = entry.result;
                Thread.startVirtualThread(() -> result.cancel(true));
            }
        }
        incoming.clear();
        assembler.clear();
        if (writing != null && writing.receipt() != null) {
            writing.receipt().completeExceptionally(error);
        }
        writing = null;
        outbox.clear(error);
    }
}
