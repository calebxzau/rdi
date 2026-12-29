package ipcprobe;

import calebxzau.rdi.mc.client.dm.v3.*;
import java.io.DataInputStream;
import java.io.OutputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import kotlin.Pair;
import kotlin.ResultKt;
import kotlin.Unit;
import kotlin.jvm.functions.Function1;
import kotlin.jvm.functions.Function2;
import kotlin.jvm.internal.DefaultConstructorMarker;

// Use the actual Core's Kotlin codec, including its unsigned value constructors.
public class PayloadCodec {
    private static final UUID FIRST = UUID.fromString("01900000-0000-7000-8000-000000000002");
    private static final UUID SECOND = UUID.fromString("01900000-0000-7000-8000-000000000003");
    private static final UUID CANDIDATE = UUID.fromString("01900000-0000-7000-8000-000000000010");
    private static final byte[] P0 = read("p0.bin");
    private static final byte[] LARGE = read("large.bin");
    private static final FileOp RAW = new FileOp.Raw(new ObjectRef(P0));
    private static final FileOp PAYLOAD = new FileOp.Raw(new ObjectRef(LARGE));

    private static byte[] read(String file) {
        try {
            return Files.readAllBytes(Path.of(file));
        } catch (Exception e) {
            throw new IllegalStateException(file, e);
        }
    }

    private static Manifest manifest(UUID host, boolean updated) throws Exception {
        var files = updated ? Map.of("level.dat", RAW, "data/large.bin", PAYLOAD) : Map.of("level.dat", RAW);
        var ctor = Manifest.class.getConstructor(UUID.class, int.class, UUID.class, Records.class,
                DefaultConstructorMarker.class);
        return ctor.newInstance(host, updated ? 2 : 1, updated ? SECOND : FIRST, new Records(Map.of(), files), null);
    }

    private static Object invoke(Object target, String name, Object... args) throws Exception {
        var method = Arrays.stream(target.getClass().getMethods())
                .filter(m -> m.getName().startsWith(name + "-") && m.getParameterCount() == args.length)
                .findFirst().orElseThrow();
        return method.invoke(target, args);
    }

    private static byte[] encode(Envelope envelope, Manifest base, String file) throws Exception {
        Function1<Key, byte[]> source = key -> key.equals(RAW.key()) ? P0 : LARGE;
        try (OutputStream out = Files.newOutputStream(Path.of(file))) {
            var result = invoke(envelope, "encode", out, base, source);
            ResultKt.throwOnFailure(result);
            return (byte[]) result;
        }
    }

    private static Reply reply(DataInputStream input) throws Exception {
        var result = invoke(Reply.Companion, "read", input);
        ResultKt.throwOnFailure(result);
        return (Reply) ((Pair<?, ?>) result).getFirst();
    }

    private static void create() throws Exception {
        var initial = new Envelope.Initial(read("meta.json"), manifest(new UUID(0, 0), false));
        encode(initial, null, "input.dmin");
        Files.write(Path.of("cold.request"), new SyncRequest(Mode.Prefetch, Cache.Empty, CANDIDATE, null).encode());
    }

    private static void upload(UUID host, UUID session, UUID player) throws Exception {
        var base = manifest(host, false);
        var target = manifest(host, true);
        var delta = new Delta(host, base.version(), target.version(), new Records(Map.of(), Map.of("data/large.bin", PAYLOAD)));
        var ctor = UploadInfo.class.getConstructor(UUID.class, UUID.class, long.class, byte[].class,
                DefaultConstructorMarker.class);
        var info = ctor.newInstance(session, player, 1700000000000L, read("mods.json"), null);
        var sha = encode(new Envelope.Upload(info, delta), base, "input.dmup");
        Files.writeString(Path.of("input.sha1"), HexFormat.of().formatHex(sha));
        try {
            encode(new Envelope.Patch(delta), base, "input.dmpt");
            throw new IllegalStateException("oversized DMPT was accepted");
        } catch (IllegalArgumentException ex) {
            if (!"DM size limit".equals(ex.getMessage())) throw ex;
            Files.delete(Path.of("input.dmpt"));
        }
        Files.write(Path.of("warm.request"), new SyncRequest(Mode.Prefetch, Cache.Ready, CANDIDATE, base.version()).encode());
        Files.write(Path.of("gap.request"), new SyncRequest(Mode.Prefetch, Cache.Ready, CANDIDATE, base.version()).encode());
        Files.write(Path.of("entries.request"), new Entries(target.version(), List.of(0)).encode());
        Files.write(Path.of("current.request"), new SyncRequest(Mode.Prefetch, Cache.Ready, CANDIDATE, target.version()).encode());
        Files.write(Path.of("expected.manifest"), target.encode());
    }

    private static void verify(UUID host) throws Exception {
        var base = manifest(host, false);
        var target = manifest(host, true);
        Function2<Key, byte[], Unit> stage = (key, data) -> {
            if (!Arrays.equals(data, key.equals(RAW.key()) ? P0 : LARGE)) throw new IllegalStateException("wrong object");
            return Unit.INSTANCE;
        };
        try (var stream = new DataInputStream(Files.newInputStream(Path.of("cold.response")))) {
            var world = reply(stream);
            if (!(world instanceof Reply.World)) throw new IllegalStateException("missing DMWD");
            var result = StreamsKt.readWorld(stream, world.getTarget(), stage);
            ResultKt.throwOnFailure(result);
            if (!base.equals(result)) throw new IllegalStateException("cold manifest changed");
        }
        try (var stream = new DataInputStream(Files.newInputStream(Path.of("gap.response")))) {
            var gap = reply(stream);
            if (!(gap instanceof Reply.ManifestBody)) throw new IllegalStateException("missing manifest");
            var result = SyncKt.readManifestBody(stream, gap.getTarget());
            ResultKt.throwOnFailure(result);
            if (!target.equals(result)) throw new IllegalStateException("target manifest changed");
        }
        try (var stream = Files.newInputStream(Path.of("entries.response"))) {
            var result = invoke(new Entries(target.version(), List.of(0)), "receive", stream, target, stage);
            ResultKt.throwOnFailure(result);
        }
        for (String file : List.of("warm.response", "current.response")) {
            try (var stream = new DataInputStream(Files.newInputStream(Path.of(file)))) {
                if (!(reply(stream) instanceof Reply.Current)) throw new IllegalStateException("missing current reply");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        switch (args[0]) {
            case "create" -> create();
            case "upload" -> upload(UUID.fromString(args[1]), UUID.fromString(args[2]), UUID.fromString(args[3]));
            case "verify" -> verify(UUID.fromString(args[1]));
            default -> throw new IllegalArgumentException(args[0]);
        }
    }
}
