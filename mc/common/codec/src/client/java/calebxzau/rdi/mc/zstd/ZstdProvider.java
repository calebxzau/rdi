package calebxzau.rdi.mc.zstd;

import java.io.File;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.net.MalformedURLException;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.HexFormat;
import java.util.Map;
import java.util.regex.Pattern;

/** RdiZstd holds this loader for the lifetime of the client, including its integrated server. */
final class ZstdProvider {
    private ZstdProvider() {}

    static ClassLoader loader() {
        String value = System.getProperty("rdi.zstd.path");
        Path jar = value == null ? legacyRuntime(System.getProperty("java.class.path", "")) : Path.of(value);
        if (!jar.isAbsolute() || !Files.isRegularFile(jar)) {
            throw new IllegalStateException("RDI的Zstd运行库路径无效，请修复启动器：" + jar);
        }
        try {
            // zstd-jni only needs java.base. Never delegate a lookup to a mod or its JarJar modules.
            return new URLClassLoader("rdi-zstd", new URL[]{jar.toUri().toURL()}, null);
        } catch (MalformedURLException error) {
            throw new IllegalStateException("无法加载RDI的Zstd运行库：" + jar, error);
        }
    }

    // Launchers through 6.10.7 share the same Core update channel. Only open their
    // exact published runtime files, never a class or resource provided by a Mod.
    private static final Map<Path, String> LEGACY = Map.of(
        Path.of("runtime/game-runtime/86dccb0868/zstd-jni-1.5.7-23-win_amd64.jar"),
        "2f4eb45a001266597262e99b8137387648a3b45be5d30cd4ce941d8747f3a373",
        Path.of("runtime/game-runtime/1e9cad8fd4/zstd-jni-1.5.7-23-linux_amd64.jar"),
        "ec711136967ebce03ab817e4039ca8b553cfd8c9b16166705a09fae8185ddf72",
        Path.of("runtime/game-runtime/52248b6440/zstd-jni-1.5.7-23-darwin_aarch64.jar"),
        "a1514a3c327391960bb8a6a01de0cde87e24f2aa8cc01db039e8d26fb547b113"
    );

    static Path legacyRuntime(String classPath) {
        for (String entry : classPath.split(Pattern.quote(File.pathSeparator))) {
            if (!entry.contains("zstd-jni-1.5.7-23-")) continue;
            Path file = Path.of(entry).normalize();
            if (!file.isAbsolute()) continue;
            for (var release : LEGACY.entrySet()) {
                if (!file.endsWith(release.getKey())) continue;
                try {
                    if (Files.size(file) > 2 * 1024 * 1024) throw new IllegalStateException("旧版Zstd运行库大小异常");
                    byte[] digest = MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(file));
                    if (!release.getValue().equals(HexFormat.of().formatHex(digest))) {
                        throw new IllegalStateException("旧版Zstd运行库校验失败，请修复启动器");
                    }
                    return file;
                } catch (IOException e) {
                    throw new UncheckedIOException("无法读取旧版Zstd运行库：" + file, e);
                } catch (NoSuchAlgorithmException e) {
                    throw new IllegalStateException(e);
                }
            }
        }
        throw new IllegalStateException("缺少rdi.zstd.path，请更新RDI启动器");
    }
}
