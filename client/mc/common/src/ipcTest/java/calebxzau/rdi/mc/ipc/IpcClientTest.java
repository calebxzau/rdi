package calebxzau.rdi.mc.ipc;

import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;

import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.Arrays;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicInteger;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.IpcClient.*;
import static calebxzau.rdi.mc.ipc.IpcMeta.Codec.*;
import static calebxzau.rdi.mc.ipc.Packet.*;
import static org.junit.jupiter.api.Assertions.*;

@Timeout(10)
class IpcClientTest {
    private static final Duration TIMEOUT = Duration.ofSeconds(3);
    private final ServerSocket server = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"));
    private final LinkedBlockingQueue<Health> health = new LinkedBlockingQueue<>();
    private final LinkedBlockingQueue<RpcReq> requests = new LinkedBlockingQueue<>();
    private final LinkedBlockingQueue<Event> events = new LinkedBlockingQueue<>();
    private final CompletableFuture<Reply> response = new CompletableFuture<>();
    private final AtomicInteger exits = new AtomicInteger();
    private final Handler handler = new Handler() {
        public CompletableFuture<Reply> onRequest(RpcReq request) {
            requests.add(request);
            return response;
        }

        public void onEvent(Event event) {
            events.add(event);
        }

        public void onHealth(Health next) {
            health.add(next);
        }

        public void onLauncherExit() {
            exits.incrementAndGet();
        }
    };
    private Socket peer;
    private IpcClient client;

    IpcClientTest() throws IOException {
        server.setSoTimeout(3000);
    }

    @AfterEach
    void close() throws IOException {
        if (client != null) {
            client.close();
        }
        if (peer != null) {
            peer.close();
        }
        server.close();
    }

    private CompletableFuture<IpcClient> connect(Duration interval, Duration timeout) throws IOException {
        var launcher = ProcessHandle.current().parent().orElseThrow();
        var connected = IpcClient.connect("{}", json -> Set.of(json), handler, server.getLocalPort(),
                launcher.pid(), launcher.info().startInstant().orElseThrow().getEpochSecond(), interval, timeout);
        peer = server.accept();
        peer.setSoTimeout(3000);
        assertEquals(new Hello(1, "{}"), read());
        return connected;
    }

    private void ready() throws Exception {
        ready(Duration.ofSeconds(15), Duration.ofSeconds(10));
    }

    private void ready(Duration interval, Duration timeout) throws Exception {
        var connected = connect(interval, timeout);
        send(new Hello(1, "{\"ok\":true}"));
        client = connected.get();
        assertEquals(Set.of("{\"ok\":true}"), client.features());
        assertEquals(Health.CONNECTED, health.take());
    }

    private void send(Packet packet) throws IOException {
        FrameCodec.write(peer.getOutputStream(), packet);
    }

    private Packet read() throws IOException {
        return FrameCodec.read(peer.getInputStream());
    }

    @Test
    void rejectsWrongHelloAndRepeatedHello() throws Exception {
        var failed = connect(TIMEOUT, TIMEOUT);
        send(new Hello(2, "{}"));
        assertInstanceOf(IOException.class, assertThrows(ExecutionException.class, failed::get).getCause());
        assertEquals(-1, peer.getInputStream().read());
        peer.close();
        ready();
        send(new Hello(1, "{}"));
        assertEquals(Health.DISCONNECTED, health.take());
        assertEquals(0, exits.get());
    }

    @Test
    void callsAndEventsAreBidirectional() throws Exception {
        ready();
        var first = client.call("first", RAW, new byte[0], TIMEOUT);
        var second = client.call("second", JSON, "{}".getBytes(), TIMEOUT);
        assertEquals(2, ((RpcReq) read()).reqId());
        assertEquals(4, ((RpcReq) read()).reqId());
        send(new RpcReq(1, new IpcMeta(RAW, false), "from.launcher", new byte[0]));
        assertEquals("from.launcher", requests.take().method());
        send(new RpcErr(4, "BUSY", "busy"));
        send(new RpcResp(2, new IpcMeta(RAW, false), new byte[]{1}));
        assertEquals(new Reply.Error("BUSY", "busy"), second.get());
        assertArrayEquals(new byte[]{1}, ((Reply.Success) first.get()).body());
        response.complete(new Reply.Success(RAW, new byte[]{2}));
        assertArrayEquals(new byte[]{2}, ((RpcResp) read()).body());

        send(new Event(new IpcMeta(RAW, false), "state", new byte[0]));
        assertEquals("state", events.take().topic());
        client.emitAndFlush("lifecycle.shutdown_progress", RAW, new byte[]{5}).get();
        assertEquals("lifecycle.shutdown_progress", ((Event) read()).topic());
        send(new Ping(-1));
        assertEquals(new Pong(-1), read());
    }

    @Test
    void cancelledAndTimedOutCallsTerminateOnce() throws Exception {
        ready();
        var first = client.call("first", RAW, new byte[0], TIMEOUT);
        assertEquals(2, ((RpcReq) read()).reqId());
        assertTrue(first.cancel(false));
        assertEquals(new Cancel(2), read());
        send(new RpcResp(2, new IpcMeta(RAW, false), new byte[0]));
        var second = client.call("second", RAW, new byte[0], Duration.ofMillis(200));
        assertEquals(4, ((RpcReq) read()).reqId());
        assertInstanceOf(TimeoutException.class, assertThrows(ExecutionException.class, second::get).getCause());
        assertEquals(new Cancel(4), read());
        send(new RpcReq(1, new IpcMeta(RAW, false), "from.launcher", new byte[0]));
        requests.take();
        send(new Cancel(1));
        send(new Cancel(1));
        assertThrows(java.util.concurrent.CancellationException.class, response::get);
        send(new Ping(17));
        assertEquals(new Pong(17), read());
    }

    @Test
    void heartbeatTimeoutKeepsConnectionAndRecoversOnMatchingPong() throws Exception {
        ready(Duration.ofMillis(400), Duration.ofMillis(50));
        Ping first = (Ping) read();
        assertEquals(Health.UNRESPONSIVE, health.take());
        assertFalse(client.emit("state", RAW, new byte[0]));
        assertTrue(client.emit("lifecycle.shutdown_progress", RAW, new byte[0]));
        assertInstanceOf(Event.class, read());
        send(new Pong(first.nonce() - 1));
        send(new Ping(7));
        assertEquals(new Pong(7), read());
        assertEquals(Health.UNRESPONSIVE, client.health());
        Ping next = (Ping) read();
        send(new Pong(next.nonce()));
        assertEquals(Health.CONNECTED, health.take());
        assertEquals(0, exits.get());
    }

    @Test
    void disconnectReleasesPendingCallsWithoutReportingParentExit() throws Exception {
        ready();
        var pending = client.call("waiting", RAW, new byte[0], TIMEOUT);
        assertInstanceOf(RpcReq.class, read());
        peer.close();
        assertEquals(Health.DISCONNECTED, health.take());
        assertInstanceOf(IOException.class, assertThrows(ExecutionException.class, pending::get).getCause());
        assertFalse(client.emit("state", RAW, new byte[0]));
        assertEquals(0, exits.get());
    }

    @Test
    void explicitCloseIsIdempotent() throws Exception {
        ready();
        client.close();
        client.close();
        assertEquals(Health.DISCONNECTED, health.take());
        assertEquals(-1, peer.getInputStream().read());
        assertEquals(0, exits.get());
    }

    @Test
    void transferLargeRequestAndResponse() throws Exception {
        ready();
        var binary = new byte[2 * 1024 * 1024];
        binary[binary.length - 1] = -1;
        var body = IpcMeta.joinJsonBin("{\"name\":\"图\"}", binary);
        var call = client.call("echo", JSON_BIN, body, TIMEOUT);
        RpcReq first = (RpcReq) read();
        assertTrue(first.meta().more());
        int offset = first.body().length;
        while (offset < body.length) {
            Chunk chunk = (Chunk) read();
            assertEquals(first.reqId(), chunk.reqId());
            assertArrayEquals(Arrays.copyOfRange(body, offset, offset + chunk.data().length), chunk.data());
            offset += chunk.data().length;
            assertEquals(offset < body.length, chunk.more());
        }
        send(new RpcResp(2, first.meta(), first.body()));
        for (int start = CHUNK_PAYLOAD_SIZE; start < body.length; start += CHUNK_PAYLOAD_SIZE) {
            int end = Math.min(start + CHUNK_PAYLOAD_SIZE, body.length);
            send(new Chunk(2, end < body.length, Arrays.copyOfRange(body, start, end)));
        }
        assertArrayEquals(body, ((Reply.Success) call.get()).body());
    }

    @Test
    void interleavedBulkReplyAndControlTraffic() throws Exception {
        ready();
        var call = client.call("echo", RAW, new byte[0], TIMEOUT);
        assertEquals(2, ((RpcReq) read()).reqId());
        var first = new byte[CHUNK_PAYLOAD_SIZE];
        send(new RpcResp(2, new IpcMeta(RAW, true), first));
        send(new RpcReq(1, new IpcMeta(RAW, true), "echo", first));
        send(new Chunk(1, false, new byte[]{5}));
        assertEquals(5, requests.take().body()[CHUNK_PAYLOAD_SIZE]);
        response.complete(new Reply.Success(RAW, new byte[16 * 1024 * 1024]));
        var start = (RpcResp) read();
        assertTrue(start.meta().more());
        send(new Ping(19));
        send(new Chunk(2, false, new byte[]{6}));
        assertEquals(6, ((Reply.Success) call.get()).body()[CHUNK_PAYLOAD_SIZE]);
        int chunks = 0;
        boolean gotPong = false;
        while (true) {
            Packet packet = read();
            if (packet instanceof Pong pong) {
                assertEquals(19, pong.nonce());
                gotPong = true;
                continue;
            }
            Chunk chunk = (Chunk) packet;
            assertEquals(1, chunk.reqId());
            chunks++;
            if (!chunk.more()) {
                break;
            }
        }
        assertTrue(gotPong);
        assertEquals(255, chunks);
    }

    @Test
    void earlyRejectionStopsPendingTransfer() throws Exception {
        ready();
        var call = client.call("echo", RAW, new byte[MAX_MESSAGE_BYTES], TIMEOUT);
        var start = (RpcReq) read();
        assertTrue(start.meta().more());
        send(new RpcErr(start.reqId(), "BUSY", "busy"));
        assertEquals(new Reply.Error("BUSY", "busy"), call.get());
        send(new Ping(27));
        int chunks = 0;
        Packet frame;
        while ((frame = read()) instanceof Chunk chunk) {
            assertTrue(chunk.more());
            chunks++;
        }
        assertTrue(chunks < MAX_MESSAGE_FRAMES - 1);
        assertEquals(new Pong(27), frame);
    }

    @Test
    void cancellationDiscardsAssemblyAndLateFrames() throws Exception {
        ready();
        Path vectors = Path.of(System.getProperty("rdi.ipc.vectors"), "vectors");
        peer.getOutputStream().write(Files.readAllBytes(vectors.resolve("cancel_mid_request.bin")));
        send(new Ping(19));
        assertEquals(new Pong(19), read());
        assertTrue(requests.isEmpty());
        peer.getOutputStream().write(Files.readAllBytes(vectors.resolve("request_65537.bin")));
        assertEquals(Health.DISCONNECTED, health.take());
        assertEquals(0, exits.get());
    }

    @Test
    void tooManyAssembliesRejectOnlyNewRequest() throws Exception {
        ready();
        var first = new byte[CHUNK_PAYLOAD_SIZE];
        for (int id = 1; id <= 9; id += 2) {
            send(new RpcReq(id, new IpcMeta(RAW, true), "echo", first));
        }
        var busy = (RpcErr) read();
        assertEquals(9, busy.reqId());
        assertEquals("BUSY", busy.code());
        send(new Chunk(9, false, new byte[]{1}));
        send(new Cancel(1));
        send(new RpcReq(11, new IpcMeta(RAW, true), "echo", first));
        send(new Chunk(11, false, new byte[]{1}));
        assertEquals(11, requests.take().reqId());
        response.complete(new Reply.Success(RAW, new byte[CHUNK_PAYLOAD_SIZE + 1]));
        assertTrue(((RpcResp) read()).meta().more());
        assertFalse(((Chunk) read()).more());
        assertEquals(Health.CONNECTED, client.health());
    }

    @Test
    void orphanChunkClosesConnection() throws Exception {
        ready();
        Path vectors = Path.of(System.getProperty("rdi.ipc.vectors"), "vectors");
        peer.getOutputStream().write(Files.readAllBytes(vectors.resolve("orphan_chunk.bin")));
        assertEquals(Health.DISCONNECTED, health.take());
        assertEquals(0, exits.get());
    }

    @Test
    void invalidLocalPayloadFailsWithoutDisconnecting() throws Exception {
        ready();
        var invalid = client.call("echo", JSON, new byte[]{-1}, TIMEOUT);
        assertInstanceOf(IOException.class, assertThrows(ExecutionException.class, invalid::get).getCause());
        assertFalse(client.emit("bad", RAW, new byte[MAX_FRAME_LEN]));
        send(new Ping(1));
        assertEquals(new Pong(1), read());
        assertEquals(Health.CONNECTED, client.health());
    }

    @Test
    void launcherIdentityRequiresMatchingStartTime() {
        var process = ProcessHandle.current();
        long startedAt = process.info().startInstant().orElseThrow().getEpochSecond();
        var guard = new ParentProcessGuard(process.pid(), startedAt + 1, exits::incrementAndGet);
        guard.watch();
        guard.recheck();
        assertEquals(1, exits.get());
        var closedGuard = new ParentProcessGuard(process.pid(), startedAt + 1, exits::incrementAndGet);
        closedGuard.close();
        closedGuard.recheck();
        assertEquals(1, exits.get());
    }
}
