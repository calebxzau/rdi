import calebxzau.rdi.media.Avif;
import calebxzau.rdi.media.OpusStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;

/** Verify the files returned by the upload C ABI through the actual game JNI classes. */
public class UploadTest {
    public static void main(String[] args) throws Exception {
        Path library = Path.of(args[0]).toAbsolutePath();
        System.setProperty("rdi.media.path", library.toString());
        byte[] file = Files.readAllBytes(library.resolveSibling("new.avif"));
        var image = Avif.decode(file, 64, Avif.Source.RDI_TEXTURE);
        var icon = Avif.decode(file, 64, Avif.Source.STANDARD);
        if (image.width() != 64 || image.height() != 64 ||
                !Arrays.equals(icon.pixels(), image.pixels())) throw new AssertionError();
        byte[] ref = Files.readAllBytes(Path.of("../../client/mediaproc/src/test/resources/legacy/alpha-gradient-high.rgba"));
        for (int i = 3; i < ref.length; i += 4) {
            if (ref[i] != image.pixels()[i]) throw new AssertionError("alpha at " + i);
        }
        try (var stream = new OpusStream(Files.newInputStream(library.resolveSibling("new.ogg")))) {
            int frames = stream.readAll().remaining() / 4;
            if (stream.channels() != 2 || Math.abs(frames - 12000) > 960) throw new AssertionError(frames);
        }
        System.out.println("Upload to game JNI checks passed");
    }
}
