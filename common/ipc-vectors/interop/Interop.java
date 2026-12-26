import calebxzau.rdi.mc.ipc.IpcClient;
import calebxzau.rdi.mc.ipc.IpcClient.Reply;
import calebxzau.rdi.mc.ipc.IpcMeta;
import calebxzau.rdi.mc.ipc.IpcMeta.Codec;
import calebxzau.rdi.mc.ipc.Packet.RpcReq;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.Arrays;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;

/** Standalone game-side fixture for the launcher's ignored IPC interop tests. */
public final class Interop implements IpcClient.Handler {
    private static final Duration LIMIT = Duration.ofSeconds(10);
    private static final byte[] EMPTY = "{}".getBytes(StandardCharsets.UTF_8);
    private volatile CompletableFuture<Reply> waiting;
    private final CompletableFuture<Void> shutdown = new CompletableFuture<>();
    private final CompletableFuture<Void> disconnected = new CompletableFuture<>();

    @Override
    public void onHealth(IpcClient.Health health) {
        if (health == IpcClient.Health.DISCONNECTED) {
            disconnected.complete(null);
        }
    }

    @Override
    public CompletableFuture<Reply> onRequest(RpcReq request) {
        try {
            return switch (request.method()) {
                case "lifecycle.shutdown" -> {
                    if (!shutdown.complete(null)) throw new IllegalStateException("duplicate shutdown");
                    yield CompletableFuture.completedFuture(new Reply.Success(
                            Codec.JSON, "{\"accepted\":true}".getBytes(StandardCharsets.UTF_8)));
                }
                case "test.echo" -> CompletableFuture.completedFuture(
                        new Reply.Success(request.meta().codec(), request.body()));
                case "test.wait" -> {
                    waiting = new CompletableFuture<>();
                    yield waiting;
                }
                case "test.cancelled" -> CompletableFuture.completedFuture(new Reply.Success(
                        Codec.JSON, Boolean.toString(waiting != null && waiting.isCancelled())
                                .getBytes(StandardCharsets.UTF_8)));
                case "screenshot.capture" -> {
                    int bytes = Integer.parseInt(new String(request.body(), StandardCharsets.UTF_8));
                    byte[] image = new byte[bytes];
                    Arrays.fill(image, (byte) 0x9a);
                    yield CompletableFuture.completedFuture(new Reply.Success(Codec.JSON_BIN,
                            IpcMeta.joinJsonBin("{\"mimeType\":\"image/png\"}", image)));
                }
                default -> CompletableFuture.completedFuture(new Reply.Error("METHOD_NOT_FOUND", "fixture"));
            };
        } catch (Exception error) {
            return CompletableFuture.failedFuture(error);
        }
    }

    private void game(String outcome) throws Exception {
        String hello = """
                {"instanceId":"%s","pid":%d,"mcVersion":"1.21.1","loader":"neoforge",
                 "coreVersion":"fixture","features":["lifecycle.v1","dm.v1"]}
                """.formatted(System.getProperty("rdi.ipc.instance"), ProcessHandle.current().pid());
        try (var client = IpcClient.connect(hello, json -> Set.of("lifecycle.v1", "dm.v1"), this)
                .get(10, TimeUnit.SECONDS)) {
            client.emit("lifecycle.ready", Codec.JSON, EMPTY);
            client.emitAndFlush("lifecycle.state", Codec.JSON,
                    "{\"state\":\"singleplayer\",\"hosting\":true}".getBytes(StandardCharsets.UTF_8)).get();
            shutdown.get(15, TimeUnit.SECONDS);
            for (String phase : new String[]{"saving_world", "final_sync", "finished"}) {
                if (phase.equals("finished") && outcome.equals("lost")) break;
                String event = """
                        {"phase":"%s","remainingMs":20000,"sync":"%s"}
                        """.formatted(phase, phase.equals("finished") ? outcome : "unknown");
                client.emitAndFlush("lifecycle.shutdown_progress", Codec.JSON, event.getBytes(StandardCharsets.UTF_8)).get();
                Thread.sleep(100);
            }
        }
    }

    public static void main(String[] args) throws Exception {
        var fixture = new Interop();
        if (System.getProperty("rdi.ipc.instance") != null) {
            fixture.game(args[0]);
            return;
        }
        var launcher = ProcessHandle.current().parent().orElseThrow();
        System.setProperty("rdi.ipc.port", args[0]);
        System.setProperty("rdi.ipc.launcherPid", Long.toString(launcher.pid()));
        System.setProperty("rdi.ipc.launcherStartedAt",
                Long.toString(launcher.info().startInstant().orElseThrow().getEpochSecond()));
        String hello = """
                {"instanceId":"interop","pid":%d,"mcVersion":"1.21.1","loader":"neoforge",
                 "coreVersion":"fixture","features":["lifecycle.v1","screenshot.v1","dm.v1"]}
                """.formatted(ProcessHandle.current().pid());
        try (var client = IpcClient.connect(hello, json -> {
            if (!json.contains("\"screenshot.v1\"") || !json.contains("\"dm.v1\"")) {
                throw new IllegalStateException("missing negotiated capabilities");
            }
            return Set.of("lifecycle.v1", "screenshot.v1", "dm.v1");
        }, fixture).get(10, TimeUnit.SECONDS)) {
            byte[] data = new byte[2 * 1024 * 1024 + 1];
            Arrays.fill(data, (byte) 0xe7);
            Reply reply = client.call("test.echo", Codec.RAW, data, LIMIT).get(10, TimeUnit.SECONDS);
            if (!(reply instanceof Reply.Success success) || !Arrays.equals(data, success.body())) {
                throw new IllegalStateException("Java-initiated echo mismatch");
            }
            var pending = client.call("test.wait", Codec.JSON, EMPTY, LIMIT);
            // The second request confirms that the first reached the Rust dispatcher.
            if (!(client.call("test.started", Codec.JSON, EMPTY, LIMIT).get(10, TimeUnit.SECONDS)
                    instanceof Reply.Success) || !pending.cancel(true)) {
                throw new IllegalStateException("Java cancellation failed");
            }
            client.emitAndFlush("lifecycle.ready", Codec.JSON, "{\"operations\":[]}".getBytes(StandardCharsets.UTF_8))
                    .get(10, TimeUnit.SECONDS);
            fixture.disconnected.get(120, TimeUnit.SECONDS);
        }
    }
}
