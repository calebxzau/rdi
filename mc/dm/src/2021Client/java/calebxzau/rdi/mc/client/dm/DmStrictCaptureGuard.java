package calebxzau.rdi.mc.client.dm;

import calebxzau.rdi.mc.syncchunk.SyncChunkKey;
import net.minecraft.server.MinecraftServer;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.resources.ResourceKey;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.storage.LevelResource;

import java.nio.file.Path;
import java.util.Set;
import java.util.concurrent.CompletableFuture;

/** Nested writes (notably POI flushes inside terrain saves) must not share failure flags. */
public final class DmStrictCaptureGuard implements AutoCloseable {
    private static volatile Session active;
    private static final ThreadLocal<DmStrictCaptureGuard> current = new ThreadLocal<>();

    public static final class Session {
        final MinecraftServer server;
        public final Path root;
        public final DmSaveHealthTracker health = new DmSaveHealthTracker();
        public volatile Set<SyncChunkKey> keep = Set.of();

        Session(MinecraftServer server) {
            this.server = server;
            root = server.getWorldPath(LevelResource.ROOT).toAbsolutePath().normalize();
        }

        public String relative(Path path) {
            Path normalized = path.toAbsolutePath().normalize();
            return normalized.startsWith(root) ? root.relativize(normalized).toString().replace('\\', '/') : null;
        }
    }

    public static synchronized Session begin(MinecraftServer server) {
        if (active == null || active.server != server) active = new Session(server);
        return active;
    }

    public static synchronized void end(MinecraftServer server) {
        if (session(server) != null) active = null;
    }

    public static Session session(MinecraftServer server) {
        Session s = active;
        return s != null && s.server == server ? s : null;
    }

    public static DmStrictCaptureGuard capture(Session session) {
        return new DmStrictCaptureGuard(session, null);
    }

    public static DmStrictCaptureGuard file(Path path) {
        Session s = active;
        String relative = s == null ? null : s.relative(path);
        return relative == null ? null : new DmStrictCaptureGuard(s, new SaveKey.File(relative));
    }

    public static void storageCloseFailed(Path folder) {
        Session session = active;
        if (session != null && session.relative(folder) != null) session.health.setStopFailed(true);
    }

    public static DmStrictCaptureGuard chunk(ServerLevel level, String folder, ChunkPos pos) {
        Session s = session(level.getServer());
        return s == null ? null : chunk(s, level.dimension(), folder, pos);
    }

    public static DmStrictCaptureGuard chunk(String world, ResourceKey<Level> dimension, String type, ChunkPos pos) {
        Session s = active;
        if (s == null || !world.equals(s.root.getFileName().toString())) return null;
        return chunk(s, dimension, type.equals("chunk") ? "region" : type, pos);
    }

    private static DmStrictCaptureGuard chunk(Session s, ResourceKey<Level> dimension, String folder, ChunkPos pos) {
        SyncChunkKey column = new SyncChunkKey(dimension.location().toString(), pos.x, pos.z);
        for (var pair : DmCheckpointKeepSet.INSTANCE.slotsOf(column)) {
            if (pair.getFirst().endsWith(folder + "/r." + pos.getRegionX() + "." + pos.getRegionZ() + ".mca"))
                return new DmStrictCaptureGuard(s, new SaveKey.Chunk(pair.getFirst(), pair.getSecond()));
        }
        return null;
    }

    private final DmStrictCaptureGuard parent = current.get();
    private final Session session;
    private final SaveKey key;
    private long generation;
    private CompletableFuture<?> submitted;
    private boolean failed, serialization, otherFailure, returned;

    private DmStrictCaptureGuard(Session session, SaveKey key) {
        this.session = session;
        this.key = key;
        generation = key instanceof SaveKey.File ? session.health.begin(key) : 0;
        current.set(this);
    }

    public static void error(boolean serialization) {
        DmStrictCaptureGuard scope = current.get();
        if (scope != null) {
            scope.failed = true;
            scope.serialization |= serialization;
            scope.otherFailure |= !serialization;
        }
    }

    // EntityStorage skips repeated empty columns. Only a real submission can
    // supersede an earlier failed write. A synchronous exception is recorded on close.
    public static void startingChunkWrite() {
        var scope = current.get();
        if (scope != null && scope.key instanceof SaveKey.Chunk && scope.generation == 0)
            scope.generation = scope.session.health.begin(scope.key);
    }

    public static boolean tracking() { return current.get() != null; }

    public static void submitted(CompletableFuture<?> future) {
        var scope = current.get();
        if (scope != null && scope.key != null) scope.submitted = future;
    }

    public void emptyEntities() {
        if (!failed && key instanceof SaveKey.Chunk chunk) session.health.entityEmpty(chunk);
    }

    public void success() { returned = true; }

    @Override public void close() {
        if (parent == null) current.remove();
        else current.set(parent);
        if (key == null) {
            if (failed) throw new IllegalStateException("存档序列化失败，请查看游戏日志");
            return;
        }
        boolean ok = returned && !failed;
        if (!ok && parent != null && parent.key == null) parent.failed = true;
        if (generation == 0) {
            if (ok) return;
            generation = session.health.begin(key);
        }
        // A codec error can accompany a failed write or an exceptional return.
        // Only a positively identified serialization-only failure can be scoped to a slot.
        boolean serializationOnly = returned && serialization && !otherFailure;
        if (submitted == null) session.health.finish(key, generation, ok, serializationOnly);
        else submitted.whenComplete((unused, failure) ->
            session.health.finish(key, generation, ok && failure == null, serializationOnly && failure == null));
    }
}
