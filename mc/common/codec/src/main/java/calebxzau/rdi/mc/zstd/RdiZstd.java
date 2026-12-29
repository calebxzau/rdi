package calebxzau.rdi.mc.zstd;

import java.io.IOException;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.nio.ByteBuffer;

import static java.lang.invoke.MethodType.methodType;

/** Binds the private zstd-jni API once, keeping its types out of the game class loader. */
public final class RdiZstd {
    private static final ClassLoader LOADER = ZstdProvider.loader();
    private static final MethodHandles.Lookup LOOKUP = MethodHandles.publicLookup();
    private static final Class<?> TYPE = type("Zstd");

    private static final MethodHandle MAGIC_NUMBER = staticMethod("magicNumber", int.class);
    private static final MethodHandle COMPRESS_BOUND = staticMethod("compressBound", long.class, long.class);
    private static final MethodHandle COMPRESS = staticMethod("compress", byte[].class, byte[].class);
    private static final MethodHandle COMPRESS_LEVEL = staticMethod("compress", byte[].class, byte[].class, int.class);
    private static final MethodHandle DECOMPRESS = staticMethod("decompress", byte[].class, byte[].class, int.class);
    private static final MethodHandle CONTENT_SIZE = staticMethod("getFrameContentSize", long.class, byte[].class);
    private static final MethodHandle FRAME_SIZE = staticMethod("findFrameCompressedSize", long.class, byte[].class);
    private static final MethodHandle BUFFER_FRAME_SIZE = staticMethod("findFrameCompressedSize", long.class, ByteBuffer.class);

    private RdiZstd() {}

    public static ClassLoader loader() {
        return LOADER;
    }

    public static int magicNumber() {
        try {
            return (int) MAGIC_NUMBER.invokeExact();
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    public static long compressBound(long size) {
        try {
            return (long) COMPRESS_BOUND.invokeExact(size);
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    public static byte[] compress(byte[] source) {
        try {
            return (byte[]) COMPRESS.invokeExact(source);
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    public static byte[] compress(byte[] source, int level) {
        try {
            return (byte[]) COMPRESS_LEVEL.invokeExact(source, level);
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    public static byte[] decompress(byte[] source, int size) {
        try {
            return (byte[]) DECOMPRESS.invokeExact(source, size);
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    public static long getFrameContentSize(byte[] source) {
        try {
            return (long) CONTENT_SIZE.invokeExact(source);
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    public static long findFrameCompressedSize(byte[] source) {
        try {
            return (long) FRAME_SIZE.invokeExact(source);
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    public static long findFrameCompressedSize(ByteBuffer source) {
        try {
            return (long) BUFFER_FRAME_SIZE.invokeExact(source);
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    static Class<?> type(String name) {
        try {
            return Class.forName("com.github.luben.zstd." + name, false, LOADER);
        } catch (ClassNotFoundException error) {
            throw new ExceptionInInitializerError(error);
        }
    }

    private static MethodHandle staticMethod(String name, Class<?> result, Class<?>... parameters) {
        try {
            return LOOKUP.findStatic(TYPE, name, methodType(result, parameters));
        } catch (ReflectiveOperationException error) {
            throw new ExceptionInInitializerError(error);
        }
    }

    static MethodHandle constructor(Class<?> owner, Class<?> result, Class<?>... parameters) {
        try {
            MethodHandle handle = LOOKUP.findConstructor(owner, methodType(void.class, parameters));
            return handle.asType(handle.type().changeReturnType(result));
        } catch (ReflectiveOperationException error) {
            throw new ExceptionInInitializerError(error);
        }
    }

    static Object constant(Class<?> owner, String name, Class<?> type) {
        try {
            MethodHandle getter = LOOKUP.findStaticGetter(owner, name, type);
            return getter.asType(methodType(Object.class)).invokeExact();
        } catch (Throwable error) {
            throw failure(error);
        }
    }

    static MethodHandle method(Class<?> owner, String name, Class<?> result, Class<?>... parameters) {
        try {
            MethodHandle handle = LOOKUP.findVirtual(owner, name, methodType(result, parameters));
            return handle.asType(handle.type().changeParameterType(0, Object.class));
        } catch (ReflectiveOperationException error) {
            throw new ExceptionInInitializerError(error);
        }
    }

    // Fluent setters return the private delegate. The public wrapper returns itself.
    static MethodHandle setter(Class<?> owner, String name, Class<?> parameter) {
        MethodHandle handle = method(owner, name, owner, parameter);
        return handle.asType(handle.type().changeReturnType(void.class));
    }

    static MethodHandle directBufferMethod(Class<?> owner, String name) {
        return method(owner, name, int.class,
                ByteBuffer.class, int.class, int.class, ByteBuffer.class, int.class, int.class);
    }

    static RuntimeException failure(Throwable error) {
        if (error instanceof Error fatal) throw fatal;
        if (error instanceof RuntimeException runtime) return runtime;
        return new IllegalStateException(error);
    }

    static RuntimeException streamFailure(Throwable error) throws IOException {
        if (error instanceof IOException io) throw io;
        return failure(error);
    }
}
