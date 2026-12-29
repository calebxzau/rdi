import calebxzau.rdi.mc.client.dm.DmHttpRoute;
import com.sun.net.httpserver.HttpServer;
import kotlin.Unit;

import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.time.Duration;
import java.util.concurrent.atomic.AtomicInteger;

/** Five minutes of real time against the built game's routing class and two local listeners. */
class RealCooldown {
    private static final HttpClient HTTP = HttpClient.newBuilder().proxy(HttpClient.Builder.NO_PROXY).build();
    private static final long START = System.nanoTime();

    private static HttpServer service(boolean fast, AtomicInteger requests) throws IOException {
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/info", exchange -> {
            int status = requests.incrementAndGet() == 1 && fast ? 504 : 200;
            System.out.printf("%.3fs %s %s %d%n", (System.nanoTime() - START) / 1e9,
                    exchange.getRequestMethod(), fast ? "accelerated" : "direct", status);
            try (exchange) {
                exchange.sendResponseHeaders(status, 2);
                exchange.getResponseBody().write(new byte[]{'{', '}'});
            }
        });
        server.start();
        return server;
    }

    private static URI uri(HttpServer server) {
        return URI.create("http://127.0.0.1:" + server.getAddress().getPort() + "/");
    }

    private static void send(DmHttpRoute route, boolean read, URI expected) {
        var builder = HttpRequest.newBuilder(route.getOrigin().resolve("info")).timeout(Duration.ofSeconds(5));
        var request = (read ? builder.GET() : builder.POST(HttpRequest.BodyPublishers.noBody())).build();
        HttpResponse<String> reply = route.send(request, read, () -> Unit.INSTANCE, (r, disconnect) -> {
            try {
                return HTTP.send(r, HttpResponse.BodyHandlers.ofString());
            } catch (IOException | InterruptedException error) {
                throw new AssertionError(error);
            }
        });
        if (!reply.uri().equals(expected.resolve("info")) || reply.statusCode() != 200) {
            throw new AssertionError(reply);
        }
    }

    public static void main(String[] args) throws Exception {
        var directCount = new AtomicInteger();
        var fastCount = new AtomicInteger();
        var direct = service(false, directCount);
        try {
            var fast = service(true, fastCount);
            try {
                var route = new DmHttpRoute(uri(direct), uri(fast), System::nanoTime);
                send(route, true, uri(direct));
                send(route, true, uri(direct));
                Thread.sleep(Duration.ofMinutes(5).plusMillis(100));
                send(route, false, uri(direct));
                send(route, true, uri(fast));
                send(route, false, uri(fast));
                if (fastCount.get() != 3 || directCount.get() != 3) throw new AssertionError("request counts");
                System.out.println("real cooldown OK");
            } finally {
                fast.stop(0);
            }
        } finally {
            direct.stop(0);
        }
    }
}
