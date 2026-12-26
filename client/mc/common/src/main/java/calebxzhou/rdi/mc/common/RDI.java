package calebxzhou.rdi.mc.common;

import java.io.IOException;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.function.BiConsumer;
import java.util.function.Consumer;

/**
 * calebxzhou @ 2026-01-06 19:34
 */
public class RDI {
    public static final boolean DEBUG;
    public static final String IHQ_URL;
    public static final String GAME_IP;
    public static final String HOST_NAME;
    // Optional: only the RDI room launch path supplies this identity.
    public static final String HOST_ID = System.getProperty("rdi.host.id");
    public static int HOST_PORT;
    //nullable
    public static UUID PLAYER_ID;
    //nullable
    public static String PLAYER_NAME;
    static {
        DEBUG = Boolean.parseBoolean(System.getProperty("rdi.debug", "false"));
        String playData = System.getProperty("rdi.play");
        if (playData != null) {
            byte[] decodedBytes = Base64.getDecoder().decode(playData.trim());
            String decoded = new String(decodedBytes, StandardCharsets.UTF_8);

            String[] lines = decoded.split("\\r?\\n");
            if (lines.length < 6) {
                throw new IllegalStateException("RDI参数错误，请重新复制参数！");
            }
            IHQ_URL = lines[0].trim();
            GAME_IP = lines[1].trim();
            HOST_NAME = lines[2].trim();
            HOST_PORT = Integer.parseInt(lines[3].trim());
            PLAYER_ID = UUID.fromString(lines[4].trim());
            PLAYER_NAME = lines[5].trim();
        }else throw new IllegalStateException("RDI参数错误，找不到游玩参数！");
    }

    public static String getAccountServiceUrl() {
        String configured = System.getProperty("rdi.dm.server", "").trim();
        URI uri = URI.create(configured);
        boolean loopback = "127.0.0.1".equals(uri.getHost()) || "[::1]".equals(uri.getHost());
        if (!("https".equals(uri.getScheme()) || ("http".equals(uri.getScheme()) && loopback))
                || uri.getHost() == null || uri.getRawUserInfo() != null
                || uri.getRawQuery() != null || uri.getRawFragment() != null
                || uri.getPort() == 0 || uri.getPort() > 65535 || uri.getRawPath().startsWith("//")) {
            throw new IllegalArgumentException("RDI账号服务地址无效，请检查rdi.dm.server");
        }
        return configured.replaceFirst("/+$", "");
    }

    public static String getTextureQueryUrl(UUID profileId, String authlibVer) {
        return getAccountServiceUrl() + "/mc-profile/" + profileId + "/clothes?authlibVer=" + authlibVer;
    }

    @FunctionalInterface
    public interface WindowIconHandler {
        void apply(String path) throws IOException;
    }

    /** Called on the client thread after game loading. Window APIs stay in the client adapter. */
    public static void applyWindowProperties(
            WindowIconHandler setIcon,
            Consumer<String> setTitle,
            BiConsumer<String, Throwable> logError
    ) {
        String iconPath = System.getProperty("rdi.window.icon");
        if (iconPath != null) {
            try {
                setIcon.apply(iconPath);
            } catch (IOException | RuntimeException | LinkageError exception) {
                logError.accept("无法设置rdi.window.icon图标：" + iconPath, exception);
            }
        }

        String title = System.getProperty("rdi.window.title");
        if (title != null) {
            if (title.isEmpty() || title.length() > 64) {
                logError.accept("忽略无效的rdi.window.title：标题长度必须为1至64个字符",
                        new IllegalArgumentException("Window title length: " + title.length()));
            } else {
                setTitle.accept(title+" @ rdi多人房间");
            }
        }
    }
}
