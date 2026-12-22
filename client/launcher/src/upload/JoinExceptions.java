// Run by the test JDK in source-file mode. Only a small ranked summary goes to MCP.
import java.nio.file.Path;
import java.time.Instant;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Objects;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

class JoinExceptions {
    private static final int LIMIT = 5;
    private static final List<Finding> best = new ArrayList<>();
    private record Finding(int score, Instant time, String type, String thread, String message,
                           List<String> frames, int count) {}

    private static String shortText(String s, int max) {
        return s.substring(0, Math.min(max, s.length())).replaceAll("\\p{Cntrl}", " ");
    }

    private static void consider(RecordedEvent event) {
        if (event.getStackTrace() == null || event.getThread() == null) return;
        String type = event.getClass("thrownClass").getName();
        // Expected classpath and reflection probes can dominate Forge startup.
        if (type.equals("java.lang.ClassNotFoundException") || type.equals("java.lang.NoSuchFieldException")
                || type.equals("java.lang.NoSuchMethodException") || type.startsWith("cpw.mods.niofs.union.UnionFileSystem$")
                || type.equals("sun.nio.fs.WindowsException") || type.equals("sun.nio.fs.UnixException")) return;
        String thread = Objects.toString(event.getThread().getJavaName(), "");
        boolean render = thread.equals("Render thread");
        boolean async = type.equals("java.util.concurrent.CompletionException");
        boolean connect = false, reload = false;
        String context = null, quickPlay = null;
        var frames = new ArrayList<String>();
        for (var frame : event.getStackTrace().getFrames()) {
            var method = frame.getMethod();
            if (method == null) continue;
            String owner = method.getType().getName();
            if (owner.startsWith("java.util.concurrent.CompletableFuture")) async = true;
            if (owner.startsWith("java.") || owner.startsWith("jdk.") || owner.startsWith("sun.")) continue;
            String line = owner + "." + method.getName() + ":" + frame.getLineNumber();
            if (owner.contains("QuickPlay") && quickPlay == null) quickPlay = line;
            if (owner.contains("QuickPlay") || owner.contains("ConnectScreen") || owner.contains("ProgressScreen")) {
                if (!connect) context = line;
                connect = true;
            } else if (owner.contains(".resources.") || owner.contains(".resource.") || owner.contains("Reload")) {
                if (!reload && !connect) context = line;
                reload = true;
            }
            if (frames.size() < 7) frames.add(line);
        }
        if (frames.isEmpty() || !(connect || reload || async || render || type.endsWith("Error"))) return;
        if (context != null && !frames.contains(context)) frames.add(context);
        if (quickPlay != null && !frames.contains(quickPlay)) frames.add(quickPlay);
        int score = (connect ? 100 : 0) + (render ? 10 : 0) + (reload ? 20 : 0) + (async ? 5 : 0);
        if (type.endsWith("Error") || type.equals("java.lang.IllegalStateException")) score += 15;
        if (type.equals("java.util.concurrent.CompletionException") || type.startsWith("java.io.")) score -= 4;
        int count = 1;
        for (int i = 0; i < best.size(); i++) {
            var previous = best.get(i);
            if (previous.type.equals(type) && previous.frames.equals(frames)) {
                count += previous.count;
                best.remove(i);
                break;
            }
        }
        best.add(new Finding(score, event.getStartTime(), type, thread,
                Objects.toString(event.getString("message"), ""), frames, count));
        best.sort(Comparator.comparingInt(Finding::score).thenComparing(Finding::time).reversed());
        if (best.size() > LIMIT) best.removeLast();
    }

    public static void main(String[] args) throws Exception {
        int total = 0;
        try (var file = new RecordingFile(Path.of(args[0]))) {
            while (file.hasMoreEvents()) {
                var event = file.readEvent();
                String name = event.getEventType().getName();
                if (name.equals("jdk.JavaExceptionThrow") || name.equals("jdk.JavaErrorThrow")) {
                    total++;
                    consider(event);
                }
            }
        }
        System.out.println("Scanned " + total + " throw events. Showing " + best.size() + " selected stacks.");
        for (var entry : best) {
            System.out.println(entry.time + " [" + shortText(entry.thread, 64) + "] "
                    + shortText(entry.type, 160) + " (x" + entry.count + ")");
            if (!entry.message.isBlank()) System.out.println("  " + shortText(entry.message, 240));
            for (String line : entry.frames) System.out.println("  at " + shortText(line, 180));
        }
    }
}
