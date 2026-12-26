import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.Signature;
import java.util.Arrays;
import java.util.Base64;
import java.util.HashMap;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.regex.Pattern;

// Ephemeral loopback-only issuer. The port picks the fixture identity, never the request body.
public class LocalTickets {
    private static final Base64.Encoder ENCODER = Base64.getUrlEncoder().withoutPadding();

    private static Map<String, String> fields(String body, String contentType) {
        var fields = new HashMap<String, String>();
        if (contentType.startsWith("application/json")) {
            var match = Pattern.compile("\\s*\\{\\s*\"aud\"\\s*:\\s*\"(api|join|tunnel)\"(?:\\s*,\\s*\"room\"\\s*:\\s*\"([a-fA-F0-9-]+)\")?\\s*}\\s*").matcher(body);
            if (!match.matches()) throw new IllegalArgumentException();
            fields.put("aud", match.group(1));
            if (match.group(2) != null) fields.put("room", match.group(2));
        } else if (contentType.startsWith("application/x-www-form-urlencoded")) {
            for (var field : body.split("&")) {
                var pair = field.split("=", 2);
                if (pair.length != 2 || fields.put(pair[0], URLDecoder.decode(pair[1], StandardCharsets.UTF_8)) != null) {
                    throw new IllegalArgumentException();
                }
            }
        } else throw new IllegalArgumentException();
        return fields;
    }

    private static void issue(HttpExchange exchange, UUID account, String name, KeyPair key) throws IOException {
        try (exchange) {
            if (!"POST".equals(exchange.getRequestMethod())
                || !"/player/dm-ticket".equals(exchange.getRequestURI().getPath())
                || !"Bearer local-test-only".equals(exchange.getRequestHeaders().getFirst("Authorization"))) {
                exchange.sendResponseHeaders(401, -1);
                return;
            }
            var input = exchange.getRequestBody().readNBytes(1025);
            if (input.length > 1024) throw new IllegalArgumentException();
            var fields = fields(new String(input, StandardCharsets.UTF_8),
                exchange.getRequestHeaders().getFirst("Content-Type"));
            var aud = fields.get("aud");
            if (!Set.of("api", "join", "tunnel").contains(aud)) throw new IllegalArgumentException();
            var room = "null";
            if (!"api".equals(aud)) room = "\"" + UUID.fromString(fields.get("room")) + "\"";
            if (fields.size() != ("api".equals(aud) ? 1 : 2)) throw new IllegalArgumentException();
            var time = System.currentTimeMillis() / 1000;
            var payload = String.format(
                "{\"v\":1,\"aud\":\"%s\",\"sub\":\"%s\",\"name\":\"%s\",\"room\":%s,\"jti\":\"%s\",\"iat\":%d,\"exp\":%d}",
                aud, account, name, room, UUID.randomUUID(), time, time + ("api".equals(aud) ? 1800 : 120));
            var body = ENCODER.encodeToString(payload.getBytes(StandardCharsets.UTF_8));
            var signature = Signature.getInstance("Ed25519");
            signature.initSign(key.getPrivate());
            signature.update(body.getBytes(StandardCharsets.US_ASCII));
            var ticket = body + "." + ENCODER.encodeToString(signature.sign());
            var response = ("{\"code\":0,\"data\":\"" + ticket + "\"}").getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/json");
            exchange.sendResponseHeaders(200, response.length);
            exchange.getResponseBody().write(response);
            System.out.println("issued " + name + " " + aud);
        } catch (Exception error) {
            System.err.println("invalid ticket request: " + error.getClass().getName());
            exchange.close();
        }
    }

    private static int listen(UUID account, String name, KeyPair key) throws IOException {
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/player/dm-ticket", exchange -> issue(exchange, account, name, key));
        server.start();
        return server.getAddress().getPort();
    }

    public static void main(String[] args) throws Exception {
        var key = KeyPairGenerator.getInstance("Ed25519").generateKeyPair();
        var pub = key.getPublic().getEncoded();
        if (args.length < 2 || args.length > 9) throw new IllegalArgumentException("Expected 2–9 players");
        var ports = new StringBuilder();
        for (int i = 0; i < args.length; i++) {
            var name = switch (i) {
                case 0 -> "LocalProbe";
                case 1 -> "GuestProbe";
                default -> "GuestProbe" + i;
            };
            ports.append(listen(UUID.fromString(args[i]), name, key)).append('\n');
        }
        var ready = Path.of("signer.ready");
        var tmp = Path.of("signer.tmp");
        Files.writeString(tmp, ports
            + Base64.getEncoder().encodeToString(Arrays.copyOfRange(pub, pub.length - 32, pub.length)));
        Files.move(tmp, ready, java.nio.file.StandardCopyOption.ATOMIC_MOVE);
    }
}
