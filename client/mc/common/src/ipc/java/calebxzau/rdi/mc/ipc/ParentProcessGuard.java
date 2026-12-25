package calebxzau.rdi.mc.ipc;

import java.util.concurrent.atomic.AtomicBoolean;

/** Observe the launcher independently of the connection and the JVM's reported parent. */
final class ParentProcessGuard implements AutoCloseable {
    private static final System.Logger LOG = System.getLogger(ParentProcessGuard.class.getName());

    private final long pid;
    private final long startedAt;
    private final Runnable onExit;
    private final AtomicBoolean active = new AtomicBoolean(true);

    ParentProcessGuard(long pid, long startedAt, Runnable onExit) {
        this.pid = pid;
        this.startedAt = startedAt;
        this.onExit = onExit;
    }

    void watch() {
        ProcessHandle process = check();
        if (process != null) {
            process.onExit().whenComplete((exited, error) -> {
                if (error == null) {
                    exited();
                } else {
                    LOG.log(System.Logger.Level.WARNING, "Launcher exit observation failed", error);
                    check();
                }
            });
        }
    }

    void recheck() {
        check();
    }

    boolean isWatching() {
        return active.get();
    }

    private ProcessHandle check() {
        if (!active.get()) {
            return null;
        }
        try {
            var process = ProcessHandle.of(pid);
            if (process.isEmpty()) {
                exited();
                return null;
            }
            var start = process.get().info().startInstant();
            if (start.isEmpty()) {
                LOG.log(System.Logger.Level.WARNING, "Launcher start time unavailable");
                return null;
            }
            if (start.get().getEpochSecond() != startedAt) {
                exited();
                return null;
            }
            return process.get();
        } catch (SecurityException | UnsupportedOperationException error) {
            LOG.log(System.Logger.Level.WARNING, "Cannot verify launcher identity", error);
            return null;
        }
    }

    private void exited() {
        if (active.compareAndSet(true, false)) {
            onExit.run();
        }
    }

    @Override
    public void close() {
        active.set(false);
    }
}
