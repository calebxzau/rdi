package ipcprobe.mixin;

import calebxzau.rdi.mc.client.dm.DmIpc;
import calebxzau.rdi.mc.client.dm.DmWorldCache;
import calebxzau.rdi.mc.client.dm.DmWorldSession;
import calebxzau.rdi.mc.client.dm.v3.Version;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.attribute.BasicFileAttributes;
import java.security.MessageDigest;
import java.util.HexFormat;
import java.util.Map;
import java.util.TreeMap;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

import static java.nio.file.LinkOption.NOFOLLOW_LINKS;
import static java.nio.file.StandardOpenOption.CREATE_NEW;
import static java.nio.file.StandardOpenOption.WRITE;

/** Check the read-only launcher call while the game still owns its final upload and cache lock. */
@Mixin(value = DmWorldSession.class, remap = false)
public abstract class InspectProbe {
    @Shadow @Final private DmWorldCache cache;
    @Shadow @Final private Path body;
    @Shadow @Final private Path metadata;
    @Shadow public abstract DmWorldSession.Meta read();

    @Inject(method = "stage", at = @At("RETURN"), require = 1, allow = 1)
    private void probe$inspect(Path original, Version target, String sha, boolean finalSave, CallbackInfo callback) {
        if (!finalSave || !Boolean.getBoolean("probe.inspect")) return;
        try {
            var before = probe$snapshot();
            DmIpc.INSTANCE.inspect(cache, read(), Files.size(body));
            var after = probe$snapshot();
            if (!before.equals(after)) {
                throw new IOException("DM inspection changed the pending upload, metadata or cache");
            }
            // DmIpc treats inspection as advisory. The harness must separately check its verification log.
            var result = "unchanged=true files=" + before.size() + " bytes=" + Files.size(body);
            Files.writeString(Path.of("inspection"), result + "\n" + String.join("\n", before.values()), CREATE_NEW, WRITE);
            System.out.println("IPC_PROBE inspection " + result);
        } catch (Exception | LinkageError error) {
            System.err.println("IPC_PROBE inspection failed");
            error.printStackTrace(System.err);
            try {
                Files.writeString(Path.of("failed"), "inspection: " + error);
            } catch (IOException reportFailure) {
                reportFailure.printStackTrace(System.err);
            }
        }
    }

    @Unique
    private Map<String, String> probe$snapshot() throws Exception {
        try (var pending = Files.list(body.getParent())) {
            if (!pending.toList().equals(java.util.List.of(body))) {
                throw new IOException("expected a single upload.dmup");
            }
        }
        var files = new TreeMap<String, String>();
        probe$record(files, body);
        probe$record(files, metadata);
        var root = cache.getRoot();
        if (!Files.isRegularFile(root.resolve("current.bin"), NOFOLLOW_LINKS)
                || !Files.isDirectory(root.resolve("manifests"), NOFOLLOW_LINKS)
                || !Files.isDirectory(root.resolve("objects"), NOFOLLOW_LINKS)) {
            throw new IOException("missing DM cache pointer, manifests or objects");
        }
        // The game holds an exclusive lock on root/lock during stage.
        probe$record(files, root.resolve("current.bin"));
        for (var folder : java.util.List.of("manifests", "objects")) {
            try (var paths = Files.walk(root.resolve(folder))) {
                for (var path : paths.toList()) {
                    if (!Files.isDirectory(path, NOFOLLOW_LINKS)) probe$record(files, path);
                }
            }
        }
        return files;
    }

    @Unique
    private void probe$record(Map<String, String> files, Path path) throws Exception {
        var attrs = Files.readAttributes(path, BasicFileAttributes.class, NOFOLLOW_LINKS);
        if (!attrs.isRegularFile()) throw new IOException("unexpected cache entry " + path);
        var digest = MessageDigest.getInstance("SHA-256");
        try (var input = Files.newInputStream(path, NOFOLLOW_LINKS)) {
            var block = new byte[64 * 1024];
            for (int count; (count = input.read(block)) >= 0;) digest.update(block, 0, count);
        }
        var name = cache.getDm().relativize(path).toString().replace('\\', '/');
        files.put(name, name + " " + attrs.size() + " " + attrs.lastModifiedTime()
                + " " + HexFormat.of().formatHex(digest.digest()));
    }
}
