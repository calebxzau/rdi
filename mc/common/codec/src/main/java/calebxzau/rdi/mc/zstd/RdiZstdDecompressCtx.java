package calebxzau.rdi.mc.zstd;

import java.io.Closeable;
import java.lang.invoke.MethodHandle;
import java.nio.ByteBuffer;

public final class RdiZstdDecompressCtx implements Closeable {
    private static final Class<?> TYPE = RdiZstd.type("ZstdDecompressCtx");
    private static final MethodHandle CREATE = RdiZstd.constructor(TYPE, Object.class);
    private static final MethodHandle MAGICLESS = RdiZstd.setter(TYPE, "setMagicless", boolean.class);
    private static final MethodHandle DICTIONARY = RdiZstd.setter(TYPE, "loadDict", byte[].class);
    private static final MethodHandle RESET = RdiZstd.method(TYPE, "reset", void.class);
    private static final MethodHandle CLOSE = RdiZstd.method(TYPE, "close", void.class);
    private static final MethodHandle DECOMPRESS = RdiZstd.method(TYPE, "decompress", byte[].class, byte[].class, int.class);
    private static final MethodHandle DIRECT = RdiZstd.directBufferMethod(TYPE, "decompressDirectByteBuffer");
    private static final MethodHandle STREAM = RdiZstd.method(TYPE, "decompressDirectByteBufferStream",
            boolean.class, ByteBuffer.class, ByteBuffer.class);

    private final Object delegate;

    public RdiZstdDecompressCtx() {
        try {
            delegate = CREATE.invokeExact();
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdDecompressCtx setMagicless(boolean enabled) {
        try {
            MAGICLESS.invokeExact(delegate, enabled);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdDecompressCtx loadDict(byte[] dictionary) {
        try {
            DICTIONARY.invokeExact(delegate, dictionary);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public void reset() {
        try {
            RESET.invokeExact(delegate);
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public byte[] decompress(byte[] source, int size) {
        try {
            return (byte[]) DECOMPRESS.invokeExact(delegate, source, size);
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public int decompressDirectByteBuffer(
            ByteBuffer destination, int destinationOffset, int destinationSize,
            ByteBuffer source, int sourceOffset, int sourceSize) {
        try {
            return (int) DIRECT.invokeExact(delegate, destination, destinationOffset, destinationSize,
                    source, sourceOffset, sourceSize);
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public boolean decompressDirectByteBufferStream(
            ByteBuffer destination, ByteBuffer source) {
        try {
            return (boolean) STREAM.invokeExact(delegate, destination, source);
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    @Override
    public void close() {
        try {
            CLOSE.invokeExact(delegate);
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }
}
