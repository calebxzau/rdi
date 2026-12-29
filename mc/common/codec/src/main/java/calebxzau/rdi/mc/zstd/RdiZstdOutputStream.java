package calebxzau.rdi.mc.zstd;

import java.io.FilterOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.lang.invoke.MethodHandle;

public final class RdiZstdOutputStream extends FilterOutputStream {
    private static final Class<?> TYPE = RdiZstd.type("ZstdOutputStreamNoFinalizer");
    private static final MethodHandle CREATE =
            RdiZstd.constructor(TYPE, OutputStream.class, OutputStream.class, int.class);
    private static final MethodHandle CHECKSUM = RdiZstd.setter(TYPE, "setChecksum", boolean.class);
    private static final MethodHandle WINDOW_LOG = RdiZstd.setter(TYPE, "setWindowLog", int.class);

    public RdiZstdOutputStream(OutputStream output, int level) throws IOException {
        super(open(output, level));
    }

    private static OutputStream open(OutputStream output, int level) throws IOException {
        try {
            return (OutputStream) CREATE.invokeExact(output, level);
        } catch (Throwable error) {
            throw RdiZstd.streamFailure(error);
        }
    }

    public RdiZstdOutputStream setChecksum(boolean enabled) throws IOException {
        try {
            CHECKSUM.invokeExact((Object) out, enabled);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.streamFailure(error);
        }
    }

    public RdiZstdOutputStream setWindowLog(int windowLog) throws IOException {
        try {
            WINDOW_LOG.invokeExact((Object) out, windowLog);
            return this;
        } catch (Throwable error) {
            throw RdiZstd.streamFailure(error);
        }
    }

    @Override
    public void write(byte[] bytes, int offset, int length) throws IOException {
        out.write(bytes, offset, length);
    }

    @Override
    public void close() throws IOException {
        // FilterOutputStream.close() would flush a separate block before ending the frame.
        out.close();
    }
}
