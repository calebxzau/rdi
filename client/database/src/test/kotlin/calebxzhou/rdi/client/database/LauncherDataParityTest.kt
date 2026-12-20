package calebxzhou.rdi.client.database

import kotlinx.coroutines.runBlocking
import java.nio.file.Files
import java.nio.file.Path
import kotlin.test.Test
import kotlin.test.assertEquals

class LauncherDataParityTest {
    @Test
    fun `launcher and Kotlin read the same legacy launch options`() = runBlocking {
        assertEquals(5L, MinecraftInstallationDatabase.SCHEMA_VERSION)
        val fixture = Path.of("../launcher/protocol/fixtures/data_v5.db")
        val dir = Files.createTempDirectory("launcher-db")
        try {
            val copy = Files.copy(fixture, dir.resolve("data.db"))
            MinecraftInstallationDatabase.open(copy).getOrThrow().use { database ->
                expectedRows.forEach { row ->
                    assertEquals(row, database.modpackLaunchOptionsStore.find(row.versionId).getOrThrow())
                }
            }
        } finally {
            dir.toFile().deleteRecursively()
        }
    }

    private val expectedRows = listOf(
        ModpackLaunchOptionsRecord(
            versionId = "fixture_custom", javaPath = "C:\\Java\\jdk-21\\bin\\java.exe", maxMemoryMb = 8192,
            jdwpEnabled = true, jdwpParam = "transport=dt_socket,server=y,suspend=n,address=*:5006",
            customJvmParams = "-Dexample=true\n-XX:+UseG1GC", forgeguardDisabled = true,
        ),
        ModpackLaunchOptionsRecord(
            versionId = "fixture_blank_jdwp", javaPath = null, maxMemoryMb = null,
            jdwpEnabled = false, jdwpParam = "  ", customJvmParams = "", forgeguardDisabled = true,
        ),
    )
}
