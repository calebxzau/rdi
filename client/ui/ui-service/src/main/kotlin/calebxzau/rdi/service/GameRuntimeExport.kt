package calebxzau.rdi.service

import calebxzau.rdi.mclaunch.RdiZstdRuntime
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import kotlin.system.exitProcess

/** Version of `manifest.json`; the Rust launcher refuses other values. */
const val GAME_RUNTIME_SCHEMA = 3

/** Export for the Slint launcher. The native archive never goes on the JVM class path. */
fun exportGameRuntime(output: File, forgeguard: File, media: File, platform: String): Result<Unit> = runCatching {
    require(forgeguard.isFile) { "缺少Forgeguard启动保护文件" }
    val library = when (platform) {
        "windows-x64" -> "rdi_media.dll"
        "linux-x64" -> "librdi_media.so"
        "macos-arm64" -> "librdi_media.dylib"
        else -> error("不支持的平台$platform")
    }
    require(media.name == "rdi-media-$platform.jar")
    java.util.zip.ZipFile(media).use { zip ->
        check((zip.getEntry("media/$platform/$library")?.size ?: 0) > 0) { "媒体库缺失或平台不匹配" }
    }
    val zstd = RdiZstdRuntime.resolve().getOrThrow()
    val all = zstd + media + forgeguard
    check(all.map { it.name }.distinct().size == all.size) { "游戏运行库文件名重复" }
    check(output.deleteRecursively() && output.mkdirs()) { "无法创建运行库目录$output" }
    all.forEach { file ->
        Files.copy(file.toPath(), output.resolve(file.name).toPath(), StandardCopyOption.COPY_ATTRIBUTES)
    }
    val manifest = buildJsonObject {
        put("schema", GAME_RUNTIME_SCHEMA)
        put("zstd", buildJsonArray { zstd.forEach { add(JsonPrimitive(it.name)) } })
        put("media", buildJsonArray { add(JsonPrimitive(media.name)) })
        put("mediaNative", media.name)
        put("mediaPlatform", platform)
        put("mediaAbi", 2)
        put("forgeguard", forgeguard.name)
    }
    output.resolve("manifest.json").writeText(manifest.toString() + "\n")
}

fun main(args: Array<String>) {
    require(args.size == 4) { "用法: GameRuntimeExport <输出目录> <forgeguard.jar> <媒体库jar> <平台>" }
    exportGameRuntime(File(args[0]), File(args[1]), File(args[2]), args[3]).onFailure { error ->
        System.err.println("导出游戏运行库失败: ${error.message}")
        error.printStackTrace()
        exitProcess(1)
    }
}
