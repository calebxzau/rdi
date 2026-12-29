package calebxzau.rdi.mc.zstd;

import java.io.FilterInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;

public final class RdiZstdInputStream extends FilterInputStream {
    private static final Class<?> TYPE = RdiZstd.type("ZstdInputStreamNoFinalizer");
    private static final Class<?> BUFFER_POOL = RdiZstd.type("BufferPool");
    private static final Object RECYCLING_POOL =
            RdiZstd.constant(RdiZstd.type("RecyclingBufferPool"), "INSTANCE", BUFFER_POOL);
    private static final MethodHandle CREATE = RdiZstd.constructor(TYPE, InputStream.class, InputStream.class);
    private static final MethodHandle CREATE_RECYCLING =
            MethodHandles.insertArguments(
                    RdiZstd.constructor(TYPE, InputStream.class, InputStream.class, BUFFER_POOL),
                    1, RECYCLING_POOL);
    private static final MethodHandle LONG_MAX = RdiZstd.setter(TYPE, "setLongMax", int.class);
    private static final MethodHandle DICTIONARY = RdiZstd.setter(TYPE, "setDict", byte[].class);

    public RdiZstdInputStream(InputStream input) throws IOException {
        this(input, false);
    }

    public RdiZstdInputStream(InputStream input, boolean recycling) throws IOException {
        super(open(input, recycling));
    }

    private static InputStream open(InputStream input, boolean recycling) throws IOException {
        MethodHandle constructor = recycling ? CREATE_RECYCLING : CREATE;
        try {
            return (InputStream) constructor.invokeExact(input);
        } catch (Throwable error) {
            throw RdiZstd.streamFailure(error);
        }
    }

    public RdiZstdInputStream setLongMax(int windowLog) throws IOException {
        try {
            LONG_MAX.invokeExact((Object) in, windowLog);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.streamFailure(error);
        }
    }

    public RdiZstdInputStream setDict(byte[] dictionary) throws IOException {
        try {
            DICTIONARY.invokeExact((Object) in, dictionary);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.streamFailure(error);
        }
    }
}
