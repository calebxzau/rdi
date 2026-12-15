package calebxzau.rdi.media;

import java.io.IOException;

/** Pixels are tightly packed straight RGBA8. */
public final class Avif {
    private Avif() {}
    public record Image(int width, int height, byte[] pixels) {}
    public enum Source { STANDARD, RDI_TEXTURE }

    public static Image decode(byte[] input, int maxDimension, Source source) throws IOException {
        java.util.Objects.requireNonNull(input);
        java.util.Objects.requireNonNull(source);
        MediaLibrary.load();
        int[] dimensions = new int[2];
        byte[] pixels = decodeNative(input, maxDimension, source == Source.RDI_TEXTURE, dimensions);
        if (pixels == null) throw new IOException("AVIF decoder returned no pixels");
        return new Image(dimensions[0], dimensions[1], pixels);
    }

    static native int abi();
    private static native byte[] decodeNative(byte[] input, int maxDimension, boolean texture, int[] dimensions)
        throws IOException;
}
