package calebxzau.rdi.media;

import java.io.Closeable;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayList;

/** Streaming Ogg Opus decoder with bounded PCM reads. */
public final class OpusStream implements Closeable {
    public static final int SAMPLE_RATE = 48_000;
    public static final int DEFAULT_LIMIT = 32 * 1024 * 1024;

    private final InputStream input;
    private final int channels;
    private long handle;
    private boolean reading;

    /** Takes ownership of input, including when opening fails. */
    public OpusStream(InputStream input) throws IOException {
        this.input = java.util.Objects.requireNonNull(input);
        try {
            MediaLibrary.load();
            long result = openNative(input);
            if (result <= 0) throw new IOException("Cannot open Ogg Opus stream (" + result + ")");
            handle = result;
            channels = channelsNative(handle);
        } catch (Throwable failure) {
            try {
                release();
            } catch (Throwable closing) {
                if (failure != closing) failure.addSuppressed(closing);
            }
            throw failure;
        }
    }

    /** Inspect only the first packet, leaving Vorbis input untouched for Minecraft. */
    public static boolean isOpus(java.io.BufferedInputStream input) throws IOException {
        input.mark(290);
        try {
            byte[] header = input.readNBytes(27);
            if (header.length != 27 || header[0] != 'O' || header[1] != 'g' ||
                header[2] != 'g' || header[3] != 'S') return false;
            int segments = Byte.toUnsignedInt(header[26]);
            byte[] sizes = input.readNBytes(segments);
            if (segments == 0 || sizes.length != segments || Byte.toUnsignedInt(sizes[0]) < 8) return false;
            return java.util.Arrays.equals(input.readNBytes(8),
                "OpusHead".getBytes(java.nio.charset.StandardCharsets.US_ASCII));
        } finally {
            input.reset();
        }
    }

    public int channels() {
        return channels;
    }

    private void checkIdle() throws IOException {
        if (handle == 0) throw new IOException("Opus stream is closed");
        // InputStream.read may run arbitrary Java code, even under a reentrant monitor.
        if (reading) throw new IOException("Recursive Opus stream operation");
    }

    public synchronized ByteBuffer read(int maxBytes) throws IOException {
        checkIdle();
        int frame = channels * Short.BYTES;
        if (maxBytes < frame) throw new IllegalArgumentException("Need at least one PCM frame");
        ByteBuffer output = ByteBuffer.allocateDirect(maxBytes - maxBytes % frame).order(ByteOrder.LITTLE_ENDIAN);
        reading = true;
        try {
            int n = readNative(handle, output);
            if (n < 0) throw new IOException("Cannot decode Ogg Opus stream (" + n + ")");
            return output.limit(n);
        } finally {
            reading = false;
        }
    }

    public ByteBuffer readAll() throws IOException {
        return readAll(DEFAULT_LIMIT);
    }

    public synchronized ByteBuffer readAll(int maxBytes) throws IOException {
        checkIdle();
        int frame = channels * Short.BYTES;
        if (maxBytes < frame) throw new IllegalArgumentException("Need at least one PCM frame");
        var chunks = new ArrayList<ByteBuffer>();
        int total = 0;
        while (true) {
            int remaining = maxBytes - total;
            ByteBuffer chunk = read(Math.max(frame, Math.min(remaining, 64 * 1024)));
            if (!chunk.hasRemaining()) break;
            if (chunk.remaining() > remaining) throw new IOException("Decoded PCM exceeds " + maxBytes + " bytes");
            total += chunk.remaining();
            chunks.add(chunk);
        }
        ByteBuffer output = ByteBuffer.allocateDirect(total).order(ByteOrder.LITTLE_ENDIAN);
        chunks.forEach(output::put);
        return output.flip();
    }

    @Override
    public synchronized void close() throws IOException {
        if (handle == 0) return;
        checkIdle();
        release();
    }

    private void release() throws IOException {
        long owned = handle;
        handle = 0;
        try {
            if (owned != 0) closeNative(owned);
        } finally {
            input.close();
        }
    }

    static native int abi();
    private static native long openNative(InputStream input) throws IOException;
    private static native int channelsNative(long handle);
    private static native int readNative(long handle, ByteBuffer out) throws IOException;
    private static native void closeNative(long handle);
}
