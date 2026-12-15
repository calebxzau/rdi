package calebxzau.rdi.service

import calebxzhou.rdi.common.serdesJson
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/** The manifest must name exactly what the service's own resolvers put on a room game's class path. */
class GameRuntimeExportTest {
    @Test
    fun `manifest matches the runtime resolvers`() {
        val root = Files.createTempDirectory("rdi-game-runtime-test").toFile()
        try {
            val agent = root.resolve("forgeguard.jar").apply { writeText("agent") }
            val output = root.resolve("out")
            output.mkdirs()
            output.resolve("stale.jar").writeText("old")
            val media = root.resolve("rdi-media-windows-x64.jar")
            java.util.zip.ZipOutputStream(media.outputStream()).use {
                it.putNextEntry(java.util.zip.ZipEntry("media/windows-x64/rdi_media.dll"))
                it.write(1)
            }
            assertTrue(exportGameRuntime(output, agent, media, "linux-x64").isFailure)
            exportGameRuntime(output, agent, media, "windows-x64").getOrThrow()
            val expected = calebxzau.rdi.mclaunch.RdiZstdRuntime.resolve().getOrThrow()
            val manifest = serdesJson.parseToJsonElement(output.resolve("manifest.json").readText()).jsonObject
            fun names(key: String) = manifest.getValue(key).jsonArray.map { it.jsonPrimitive.content }
            assertEquals(GAME_RUNTIME_SCHEMA, manifest.getValue("schema").jsonPrimitive.int)
            assertEquals(2, manifest.getValue("mediaAbi").jsonPrimitive.int)
            assertTrue(names("media").none { "mediaproc" in it })
            assertEquals(expected.map { it.name }, names("zstd"))
            assertEquals(listOf(media.name), names("media"))
            assertEquals(media.name, manifest.getValue("mediaNative").jsonPrimitive.content)
            assertTrue(media.name in names("media"))
            assertEquals("windows-x64", manifest.getValue("mediaPlatform").jsonPrimitive.content)
            assertEquals("forgeguard.jar", manifest.getValue("forgeguard").jsonPrimitive.content)
            (expected + media).forEach { file ->
                assertTrue(output.resolve(file.name).readBytes().contentEquals(file.readBytes()), file.name)
            }
            assertTrue(!output.resolve("stale.jar").exists(), "旧文件应被移除")
        } finally {
            root.deleteRecursively()
        }
    }
}
