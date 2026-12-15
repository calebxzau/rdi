import calebxzau.rdi.media.OpusStream;
import java.io.*;
import java.nio.*;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;

public class OpusStreamTest {
    private static final Path LEGACY = Path.of("../../client/mediaproc/src/test/resources/legacy");

    static byte[] input(String name) throws IOException {
        return Files.readAllBytes(LEGACY.resolve(name + ".ogg"));
    }

    static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    static class Source extends FilterInputStream {
        int closes;
        int remaining = Integer.MAX_VALUE;
        final IOException problem = new IOException("simulated input failure");
        Source(byte[] bytes) { super(new ByteArrayInputStream(bytes)); }
        public int read(byte[] b, int off, int len) throws IOException {
            if (remaining <= 0) throw problem;
            int n = super.read(b, off, Math.min(Math.min(len, remaining), 17));
            remaining -= Math.max(n, 0);
            return n;
        }
        public void close() throws IOException {
            closes++;
            super.close();
        }
    }

    static void sample(String name, int channels) throws Exception {
        byte[] raw = input(name);
        byte[] ref = Files.readAllBytes(LEGACY.resolve(name + ".pcm"));
        Source source = new Source(raw);
        OpusStream decoder = new OpusStream(source);
        ByteBuffer result;
        try (decoder) {
            check(decoder.channels() == channels);
            result = decoder.readAll(ref.length);
            check(result.isDirect() && result.order() == ByteOrder.LITTLE_ENDIAN);
            check(result.remaining() == ref.length && decoder.read(37).remaining() == 0);
        }
        decoder.close();
        check(source.closes == 1);
        try { decoder.read(32); throw new AssertionError(); } catch (IOException expected) {}
        ByteBuffer expected = ByteBuffer.wrap(ref).order(ByteOrder.LITTLE_ENDIAN);
        double squares = 0;
        for (int i = 0; i < ref.length; i += 2) {
            double diff = result.getShort(i) - expected.getShort(i);
            squares += diff * diff;
        }
        double rms = Math.sqrt(squares / (ref.length / 2)) / 32768;
        System.out.printf(Locale.ROOT, "%s channels=%d bytes=%d rms=%.5f%%%n", name, channels, ref.length, rms * 100);
        check(rms <= 0.01);
        try (var stream = new OpusStream(new ByteArrayInputStream(raw))) {
            while (true) {
                var chunk = stream.read(1031);
                if (!chunk.hasRemaining()) break;
                check(chunk.remaining() % (channels * 2) == 0);
                while (chunk.hasRemaining()) check(result.get() == chunk.get());
            }
            check(!result.hasRemaining());
        }
    }

    static int decodedSize(byte[] bytes) throws Exception {
        try (var stream = new OpusStream(new ByteArrayInputStream(bytes))) {
            return stream.readAll().remaining();
        }
    }

    public static void main(String[] args) throws Exception {
        System.setProperty("rdi.media.path", Path.of(args[0]).toAbsolutePath().toString());
        for (String name : List.of("mono-tone", "vorbis-tone", "flac-tone")) {
            byte[] data = input(name);
            try (var source = new BufferedInputStream(new ByteArrayInputStream(data), 16)) {
                check(OpusStream.isOpus(source) == name.equals("mono-tone"));
                check(Arrays.equals(data, source.readAllBytes()));
            }
        }
        sample("mono-tone", 1);
        sample("dual-tone", 2);
        sample("surround-tone", 2);
        Source bad = new Source(input("vorbis-tone"));
        try (var ignored = new OpusStream(bad)) { throw new AssertionError(); }
        catch (IOException expected) { check(bad.closes == 1); }
        byte[] audio = input("silence-11s");
        Source failing = new Source(audio);
        failing.remaining = 2048;
        try (var stream = new OpusStream(failing)) {
            stream.readAll();
            throw new AssertionError();
        } catch (IOException expected) {
            if (expected != failing.problem) throw expected;
            check(failing.closes == 1);
        }
        try (var stream = new OpusStream(new ByteArrayInputStream(audio))) {
            stream.readAll(1025);
            throw new AssertionError();
        } catch (IOException expected) { check(expected.getMessage().contains("exceeds")); }
        int full = decodedSize(audio);
        check(full == 2_113_296);
        int part = decodedSize(Arrays.copyOf(audio, audio.length / 2));
        check(part > 0 && part < full);
        Arrays.fill(audio, audio.length / 2, audio.length / 2 + 64, (byte) 85);
        int damaged = decodedSize(audio);
        check(damaged > 0 && damaged <= full);
        Source openError = new Source(audio);
        openError.remaining = 0;
        try (var ignored = new OpusStream(openError)) { throw new AssertionError(); }
        catch (IOException expected) { check(expected == openError.problem && openError.closes == 1); }
        var pool = Executors.newFixedThreadPool(4);
        try (var stream = new OpusStream(new Source(input("dual-tone")))) {
            Source concurrent = new Source(input("silence-11s"));
            OpusStream shared = new OpusStream(concurrent);
            CountDownLatch started = new CountDownLatch(1);
            var reader = pool.submit(() -> {
                check(shared.read(256).remaining() == 256);
                started.countDown();
                for (;;) {
                    try {
                        if (!shared.read(1024).hasRemaining()) break;
                    } catch (IOException closed) {
                        if (!closed.getMessage().contains("closed")) throw closed;
                        break;
                    }
                }
                return true;
            });
            check(started.await(10, TimeUnit.SECONDS));
            pool.submit(() -> { shared.close(); return true; }).get(10, TimeUnit.SECONDS);
            check(reader.get(10, TimeUnit.SECONDS) && concurrent.closes == 1);
            check(pool.submit(() -> stream.readAll().remaining()).get(10, TimeUnit.SECONDS) == 95376);
        } finally {
            pool.shutdownNow();
        }
        System.out.println("JNI checks passed");
    }
}
