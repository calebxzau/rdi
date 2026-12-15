import calebxzau.rdi.media.Avif;
import java.io.IOException;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;
import static calebxzau.rdi.media.Avif.Source.*;

public class AvifTest {
    private static void invalid(byte[] bytes, int limit) throws Exception {
        try {
            Avif.decode(bytes, limit, RDI_TEXTURE);
            throw new AssertionError("Unexpected decode success");
        } catch (IOException expected) {
            if (expected.getMessage() == null) throw expected;
        }
    }

    public static void main(String[] args) throws Exception {
        System.setProperty("rdi.media.path", Path.of(args[0]).toAbsolutePath().toString());
        var root = Path.of("../../client/mediaproc/src/test/resources/legacy");
        var pool = Executors.newFixedThreadPool(8);
        try {
            for (String name : List.of("alpha-gradient-high", "alpha-gradient-low", "odd-63x63",
                    "odd-64x63", "odd-63x64")) {
                Path dir = name.startsWith("odd") ? Path.of("tests") : root;
                byte[] bytes = Files.readAllBytes(dir.resolve(name + ".avif"));
                byte[] reference = Files.readAllBytes(dir.resolve(name + ".rgba"));
                var image = Avif.decode(bytes, 64, RDI_TEXTURE);
                if (image.width() * image.height() * 4 != reference.length ||
                        image.pixels().length != reference.length) throw new AssertionError(name);
                int max = 0;
                for (int i = 0; i < reference.length; i++) {
                    max = Math.max(max, Math.abs((reference[i] & 255) - (image.pixels()[i] & 255)));
                }
                System.out.println(name + " max error " + max);
                if (max > 2) throw new AssertionError(name);
                invalid(bytes, 32);
                invalid(Arrays.copyOf(bytes, bytes.length - 1), 64);
                var jobs = new ArrayList<Future<byte[]>>();
                for (int i = 0; i < 32; i++) {
                    jobs.add(pool.submit(() -> Avif.decode(bytes, 64, RDI_TEXTURE).pixels()));
                }
                for (var job : jobs) {
                    if (!Arrays.equals(image.pixels(), job.get(10, TimeUnit.SECONDS))) throw new AssertionError(name);
                }
            }
        } finally {
            pool.shutdownNow();
        }
        invalid(new byte[0], 1024);
        invalid(new byte[64 * 1024 * 1024 + 1], 1024);
        var icon = Avif.decode(Files.readAllBytes(Path.of("../../client/launcher/assets/sponsor.avif")), 256, STANDARD);
        if (icon.width() != 256 || icon.height() != 256) throw new AssertionError();
        System.out.println("AVIF JNI checks passed");
    }
}
