package calebxzau.rdi.media;

import java.nio.file.Path;

/** One absolute library path supplied by the launcher or the development run. */
public final class MediaLibrary {
    private static boolean ready;

    private MediaLibrary() {}

    public static synchronized void load() {
        if (ready) return;
        String path = System.getProperty("rdi.media.path");
        if (path == null || !Path.of(path).isAbsolute()) {
            throw new IllegalStateException("Missing absolute -Drdi.media.path");
        }
        System.load(path);
        if (Avif.abi() != 2 || OpusStream.abi() != 2) {
            throw new UnsatisfiedLinkError("Incompatible rdi_media ABI");
        }
        ready = true;
    }
}
