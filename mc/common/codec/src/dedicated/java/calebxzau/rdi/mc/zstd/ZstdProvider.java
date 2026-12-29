package calebxzau.rdi.mc.zstd;

/** Dedicated hosts and offline backup tools already supply zstd-jni in their own runtime. */
final class ZstdProvider {
    private ZstdProvider() {}

    static ClassLoader loader() {
        return ZstdProvider.class.getClassLoader();
    }
}
