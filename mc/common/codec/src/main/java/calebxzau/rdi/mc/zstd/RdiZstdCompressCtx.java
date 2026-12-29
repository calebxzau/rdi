package calebxzau.rdi.mc.zstd;

import java.io.Closeable;
import java.lang.invoke.MethodHandle;
import java.nio.ByteBuffer;

public final class RdiZstdCompressCtx implements Closeable {
    private static final Class<?> TYPE = RdiZstd.type("ZstdCompressCtx");
    private static final MethodHandle CREATE = RdiZstd.constructor(TYPE, Object.class);
    private static final MethodHandle LEVEL = RdiZstd.setter(TYPE, "setLevel", int.class);
    private static final MethodHandle CHECKSUM = RdiZstd.setter(TYPE, "setChecksum", boolean.class);
    private static final MethodHandle DICT_ID = RdiZstd.setter(TYPE, "setDictID", boolean.class);
    private static final MethodHandle CONTENT_SIZE = RdiZstd.setter(TYPE, "setContentSize", boolean.class);
    private static final MethodHandle WINDOW_LOG = RdiZstd.setter(TYPE, "setWindowLog", int.class);
    private static final MethodHandle LONG = RdiZstd.setter(TYPE, "setLong", int.class);
    private static final MethodHandle MAGICLESS = RdiZstd.setter(TYPE, "setMagicless", boolean.class);
    private static final MethodHandle DICTIONARY = RdiZstd.setter(TYPE, "loadDict", byte[].class);
    private static final MethodHandle RESET = RdiZstd.method(TYPE, "reset", void.class);
    private static final MethodHandle CLOSE = RdiZstd.method(TYPE, "close", void.class);
    private static final MethodHandle COMPRESS = RdiZstd.method(TYPE, "compress", byte[].class, byte[].class);
    private static final MethodHandle DIRECT = RdiZstd.directBufferMethod(TYPE, "compressDirectByteBuffer");
    private static final MethodHandle STREAM = RdiZstd.method(TYPE, "compressDirectByteBufferStream",
            boolean.class, ByteBuffer.class, ByteBuffer.class, RdiZstd.type("EndDirective"))
            .asType(java.lang.invoke.MethodType.methodType(
                    boolean.class, Object.class, ByteBuffer.class, ByteBuffer.class, Object.class));
    private static final MethodHandle PLEDGE = RdiZstd.method(TYPE, "setPledgedSrcSize", void.class, long.class);

    private final Object delegate;

    public RdiZstdCompressCtx() {
        try {
            delegate = CREATE.invokeExact();
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx setLevel(int level) {
        try {
            LEVEL.invokeExact(delegate, level);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx setChecksum(boolean enabled) {
        try {
            CHECKSUM.invokeExact(delegate, enabled);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx setDictID(boolean enabled) {
        try {
            DICT_ID.invokeExact(delegate, enabled);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx setContentSize(boolean enabled) {
        try {
            CONTENT_SIZE.invokeExact(delegate, enabled);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx setWindowLog(int windowLog) {
        try {
            WINDOW_LOG.invokeExact(delegate, windowLog);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx setLong(int windowLog) {
        try {
            LONG.invokeExact(delegate, windowLog);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx setMagicless(boolean enabled) {
        try {
            MAGICLESS.invokeExact(delegate, enabled);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public RdiZstdCompressCtx loadDict(byte[] dictionary) {
        try {
            DICTIONARY.invokeExact(delegate, dictionary);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public void setPledgedSrcSize(long size) {
        try {
            PLEDGE.invokeExact(delegate, size);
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

    public byte[] compress(byte[] source) {
        try {
            return (byte[]) COMPRESS.invokeExact(delegate, source);
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public int compressDirectByteBuffer(
            ByteBuffer destination, int destinationOffset, int destinationSize,
            ByteBuffer source, int sourceOffset, int sourceSize) {
        try {
            return (int) DIRECT.invokeExact(delegate, destination, destinationOffset, destinationSize,
                    source, sourceOffset, sourceSize);
        } catch (Throwable error) {
            throw RdiZstd.failure(error);
        }
    }

    public boolean compressDirectByteBufferStream(
            ByteBuffer destination, ByteBuffer source, RdiEndDirective directive) {
        try {
            return (boolean) STREAM.invokeExact(delegate, destination, source, directive.delegate);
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
