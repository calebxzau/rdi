package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.serdesJson
import calebxzhou.rdi.master.exception.ParamError
import calebxzhou.rdi.master.net.response
import io.ktor.client.request.get
import io.ktor.client.statement.bodyAsBytes
import io.ktor.client.statement.bodyAsText
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.install
import io.ktor.server.plugins.statuspages.StatusPages
import io.ktor.server.routing.routing
import io.ktor.server.testing.testApplication
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.io.File
import java.nio.file.Files
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class LauncherReleaseStoreTest {
    private val rootDir: File = Files.createTempDirectory("launcher-release-store").toFile()
    private val store = LauncherReleaseStore(rootDir)

    private val exe = "1a".repeat(20)
    private val oldExe = "2b".repeat(20)
    private val olderExe = "3c".repeat(20)
    private val catalog = "4d".repeat(20)

    @AfterTest
    fun cleanUp() {
        rootDir.deleteRecursively()
    }

    private fun file(
        path: String,
        slot: String,
        sha1: String,
        patches: List<LauncherReleaseStore.Patch> = emptyList(),
    ) = LauncherReleaseStore.ManifestFile(path, slot, sha1, size = 10, zstSize = 5, patches = patches)

    private fun defaultFiles() = listOf(
        file(
            "start.exe", "launcher", exe,
            listOf(LauncherReleaseStore.Patch(oldExe, 3), LauncherReleaseStore.Patch(olderExe, 4)),
        ),
        file("runtime/mod_catalog.db", "mod-catalog", catalog),
    )

    private fun writeRelease(
        version: String = "6.8.0",
        platform: String = "windows-x64",
        files: List<LauncherReleaseStore.ManifestFile> = defaultFiles(),
        manifest: LauncherReleaseStore.Manifest = LauncherReleaseStore.Manifest(1, version, platform, files),
        blobs: Boolean = true,
    ) {
        val platformDir = rootDir.resolve(platform).also { it.mkdirs() }
        platformDir.resolve("$version.json").writeText(serdesJson.encodeToString(manifest))
        platformDir.resolve(LauncherReleaseStore.LATEST_FILE_NAME).writeText("$version\n")
        if (blobs) files.forEach { writeBlob(it.sha1) }
    }

    private fun writeBlob(sha1: String, body: String = "blob $sha1") {
        rootDir.resolve("blobs").also { it.mkdirs() }.resolve("$sha1.zst").writeText(body)
    }

    private fun writePatch(from: String, to: String, body: String = "patch") {
        rootDir.resolve("patches").also { it.mkdirs() }.resolve("$from-$to.zst").writeText(body)
    }

    @Test
    fun `latest keeps only patches that are on disk`() {
        writeRelease()
        writePatch(oldExe, exe)
        val manifest = store.latest("windows-x64")
        assertEquals("6.8.0", manifest.version)
        val launcher = manifest.files.single { it.slot == "launcher" }
        assertEquals(listOf(LauncherReleaseStore.Patch(oldExe, 3)), launcher.patches)
    }

    @Test
    fun `latest refuses a release with a missing blob`() {
        writeRelease(blobs = false)
        writeBlob(exe)
        val error = assertFailsWith<RequestError> { store.latest("windows-x64") }
        assertTrue(error.message!!.contains("上传完整"), error.message)
    }

    @Test
    fun `latest refuses unknown platforms and missing files`() {
        assertFailsWith<RequestError> { store.latest("../windows-x64") }
        assertFailsWith<RequestError> { store.latest("Windows") }
        assertFailsWith<RequestError> { store.latest("freebsd-x64") }
        assertFailsWith<RequestError> { store.latest("windows-x64") }
        assertFailsWith<RequestError> { store.latest("linux-x64") }
        assertFailsWith<RequestError> { store.latest("macos-arm64") }
        rootDir.resolve("windows-x64").mkdirs()
        rootDir.resolve("windows-x64/latest.txt").writeText("6.8.0")
        assertFailsWith<RequestError> { store.latest("windows-x64") }
        rootDir.resolve("windows-x64/latest.txt").writeText("../6.8.0")
        assertFailsWith<RequestError> { store.latest("windows-x64") }
        rootDir.resolve("windows-x64/latest.txt").writeText("6.8.0-beta")
        assertFailsWith<RequestError> { store.latest("windows-x64") }
    }

    @Test
    fun `latest supports unix platforms and rejects cross-platform manifests`() {
        val unixFiles = listOf(
            file("start", "launcher", exe),
            file("runtime/mod_catalog.db", "mod-catalog", catalog),
        )
        for (platform in listOf("linux-x64", "macos-arm64")) {
            writeRelease(version = "6.8.5", platform = platform, files = unixFiles)
            val manifest = store.latest(platform)
            assertEquals("6.8.5", manifest.version)
            assertEquals(platform, manifest.platform)
            assertEquals("start", manifest.files.single { it.slot == "launcher" }.path)

            // Reject Windows entry or DXC files inside a Unix manifest.
            writeRelease(version = "6.8.5", platform = platform, files = defaultFiles())
            assertFailsWith<RequestError>("$platform with start.exe") { store.latest(platform) }

            writeRelease(
                version = "6.8.5",
                platform = platform,
                files = unixFiles + file("dxcompiler.dll", "dxcompiler", oldExe),
            )
            assertFailsWith<RequestError>("$platform with dxcompiler.dll") { store.latest(platform) }

            writeRelease(
                version = "6.8.5",
                platform = platform,
                files = unixFiles + file("LICENSE-LLVM.txt", "dxcompiler-license", oldExe),
            )
            assertFailsWith<RequestError>("$platform with LICENSE-LLVM.txt") { store.latest(platform) }

            // Reject launcher entry with wrong slot or launcher slot on non-entry file.
            writeRelease(version = "6.8.5", platform = platform, files = listOf(file("start", "other", exe)))
            assertFailsWith<RequestError>("$platform wrong slot") { store.latest(platform) }

            writeRelease(version = "6.8.5", platform = platform, files = listOf(file("runtime/mod_catalog.db", "launcher", catalog)))
            assertFailsWith<RequestError>("$platform launcher slot on runtime") { store.latest(platform) }
        }

        // Reject Unix entry inside a Windows manifest.
        writeRelease(version = "6.8.5", platform = "windows-x64", files = unixFiles)
        assertFailsWith<RequestError>("windows with start") { store.latest("windows-x64") }

        writeRelease(
            version = "6.8.5",
            platform = "windows-x64",
            files = defaultFiles() + file("start", "unix-entry", oldExe),
        )
        assertFailsWith<RequestError>("windows with extra start") { store.latest("windows-x64") }

        // Keep reading existing Windows manifests with DXC and license.
        writeRelease(
            version = "6.8.4",
            platform = "windows-x64",
            files = defaultFiles() + listOf(
                file("dxcompiler.dll", "dxcompiler", oldExe),
                file("LICENSE-LLVM.txt", "dxcompiler-license", olderExe),
            ),
        )
        assertEquals(4, store.latest("windows-x64").files.size)
    }

    @Test
    fun `latest refuses a manifest that does not match its file`() {
        val cases = listOf(
            LauncherReleaseStore.Manifest(2, "6.8.0", "windows-x64", defaultFiles()),
            LauncherReleaseStore.Manifest(1, "6.8.1", "windows-x64", defaultFiles()),
            LauncherReleaseStore.Manifest(1, "6.8.0", "linux-x64", defaultFiles()),
            LauncherReleaseStore.Manifest(1, "6.8.0", "windows-x64", defaultFiles().drop(1)),
            LauncherReleaseStore.Manifest(1, "6.8.0", "windows-x64", listOf(file("start.exe", "other", exe))),
        )
        for (manifest in cases) {
            writeRelease(manifest = manifest)
            assertFailsWith<RequestError>(manifest.toString()) { store.latest("windows-x64") }
        }
        rootDir.resolve("windows-x64/6.8.0.json").writeText("{not json")
        assertFailsWith<RequestError> { store.latest("windows-x64") }
    }

    @Test
    fun `latest refuses bad files`() {
        val exeFile = defaultFiles().first()
        val bad = listOf(
            file("runtime/../start.exe", "a", catalog),
            file("runtime/../start", "a", catalog),
            file("runtime/./x.jar", "a", catalog),
            file("runtime//x.jar", "a", catalog),
            file("runtime\\x.jar", "a", catalog),
            file("runtime/x\\..\\y.jar", "a", catalog),
            file("/runtime/x.jar", "a", catalog),
            file("C:/runtime/x.jar", "a", catalog),
            file("lib/x.jar", "a", catalog),
            file("runtime/", "a", catalog),
            file("runtime/x.jar.", "a", catalog),
            file("runtime/installed.json", "a", catalog),
            file("runtime/INSTALLED.JSON", "a", catalog),
            file("runtime/update-pending.json", "a", catalog),
            file("runtime/update-skip.json", "a", catalog),
            file("runtime/update-switch.json", "a", catalog),
            file("runtime/UPDATE-CUSTOM.json", "a", catalog),
            file("runtime/.staging/x.jar", "a", catalog),
            file("runtime/.STAGING/x.jar", "a", catalog),
            file("runtime/.hidden", "a", catalog),
            file("runtime/mod_catalog.db.partial", "a", catalog),
            file("runtime/mod_catalog.db.old", "a", catalog),
            file("runtime/mod_catalog.db.old-123", "a", catalog),
            file("runtime/mod_catalog.db.failed-123", "a", catalog),
            file("runtime/mod_catalog.db.bak", "a", catalog),
            file("start.exe.old", "a", catalog),
            file("START.EXE", "a", catalog),
            file("runtime/x.jar", "launcher", catalog),
            file("runtime/x.jar", "Bad Slot", catalog),
            file("runtime/x.jar", "a", catalog.uppercase()),
            file("runtime/x.jar", "a", "4".repeat(39)),
            file("runtime/x.jar", "a", catalog, listOf(LauncherReleaseStore.Patch(catalog, 1))),
            file("runtime/x.jar", "a", catalog, listOf(LauncherReleaseStore.Patch(exe, 1), LauncherReleaseStore.Patch(exe, 2))),
            file("runtime/x.jar", "a", catalog, listOf(LauncherReleaseStore.Patch(exe, 0))),
            file("runtime/x.jar", "a", catalog).copy(zstSize = 0),
        )
        for (entry in bad) {
            writeRelease(files = listOf(exeFile, entry))
            assertFailsWith<RequestError>(entry.toString()) { store.latest("windows-x64") }
        }
        writeRelease(files = listOf(exeFile, file("runtime/game-runtime/0a1b/kotlin-stdlib-2.4.21.jar", "kotlin-stdlib", catalog)))
        assertEquals(2, store.latest("windows-x64").files.size)
    }

    @Test
    fun `allowed paths`() {
        assertTrue(LauncherReleaseStore.isAllowedPath("start.exe"))
        assertTrue(LauncherReleaseStore.isAllowedPath("dxcompiler.dll"))
        assertTrue(LauncherReleaseStore.isAllowedPath("LICENSE-LLVM.txt"))
        assertTrue(LauncherReleaseStore.isAllowedPath("runtime/game-runtime/manifest.json"))
        assertFalse(LauncherReleaseStore.isAllowedPath("windows-x64", "start"))
        assertFalse(LauncherReleaseStore.isAllowedPath("config.toml"))
        assertFalse(LauncherReleaseStore.isAllowedPath("data.db"))
        assertFalse(LauncherReleaseStore.isAllowedPath("runtime"))
        assertFalse(LauncherReleaseStore.isAllowedPath("runtime/a:b"))
        for (platform in listOf("linux-x64", "macos-arm64")) {
            assertTrue(LauncherReleaseStore.isAllowedPath(platform, "start"))
            assertTrue(LauncherReleaseStore.isAllowedPath(platform, "runtime/mod_catalog.db"))
            assertFalse(LauncherReleaseStore.isAllowedPath(platform, "start.exe"))
            assertFalse(LauncherReleaseStore.isAllowedPath(platform, "dxcompiler.dll"))
            assertFalse(LauncherReleaseStore.isAllowedPath(platform, "LICENSE-LLVM.txt"))
            assertFalse(LauncherReleaseStore.isAllowedPath(platform, "rdi.sh"))
            assertFalse(LauncherReleaseStore.isAllowedPath(platform, "RDI.command"))
        }
        assertFalse(LauncherReleaseStore.isAllowedPath("freebsd-x64", "start"))
    }

    @Test
    fun `blob and patch lookups`() {
        writeBlob(exe)
        writePatch(oldExe, exe)
        assertEquals("blob $exe", store.blob(exe)!!.readText())
        assertNull(store.blob(catalog))
        assertEquals("patch", store.patch(oldExe, exe)!!.readText())
        assertNull(store.patch(olderExe, exe))
        assertFailsWith<IllegalArgumentException> { store.blob("../$exe") }
        assertFailsWith<IllegalArgumentException> { store.patch(oldExe, exe.uppercase()) }
    }

    @Test
    fun `only serve existing portable archives for their own platform and digest`() = testApplication {
        val digest = "ae".repeat(32)
        val file = rootDir.resolve("bootstrap/linux-x64/${digest}.tar.gz")
        file.parentFile.mkdirs()
        file.writeText("portable")
        application { routing { launcherUpdateRoutes(store) } }
        val url = "/update2/linux-x64/bootstrap"
        assertEquals("portable", client.get("$url/$digest").bodyAsText())
        assertEquals(HttpStatusCode.NotFound, client.get("/update2/macos-arm64/bootstrap/$digest").status)
        assertEquals(HttpStatusCode.NotFound, client.get("$url/${digest}.tar.gz").status)
        assertNull(store.bootstrap("../linux-x64", digest))
        assertNull(store.bootstrap("linux-x64", "../$digest"))
        assertNull(store.bootstrap("windows-x64", digest))
    }

    @Test
    fun `update2 routes`() = testApplication {
        writeRelease()
        writeBlob(exe, "exe bytes")
        writePatch(oldExe, exe, "patch bytes")
        application {
            install(StatusPages) {
                exception<ParamError> { call, cause -> call.response<Unit>(code = -1, msg = cause.message ?: "", data = null) }
                exception<RequestError> { call, cause -> call.response<Unit>(code = -1, msg = cause.message ?: "", data = null) }
            }
            routing { launcherUpdateRoutes(store) }
        }

        val latest = client.get("/update2/windows-x64/latest")
        assertEquals(HttpStatusCode.OK, latest.status)
        val body = Json.parseToJsonElement(latest.bodyAsText()).jsonObject
        assertEquals(0, body["code"]!!.jsonPrimitive.int)
        val manifest = serdesJson.decodeFromJsonElement(LauncherReleaseStore.Manifest.serializer(), body["data"]!!)
        assertEquals(store.latest("windows-x64"), manifest)

        val unknown = Json.parseToJsonElement(client.get("/update2/linux-x64/latest").bodyAsText()).jsonObject
        assertEquals(-1, unknown["code"]!!.jsonPrimitive.int)

        val blob = client.get("/update2/blob/$exe")
        assertEquals(HttpStatusCode.OK, blob.status)
        assertContentEquals("exe bytes".toByteArray(), blob.bodyAsBytes())
        assertTrue(blob.headers[HttpHeaders.CacheControl]!!.contains("immutable"))
        assertEquals(HttpStatusCode.NotFound, client.get("/update2/blob/${"9".repeat(40)}").status)
        assertEquals(HttpStatusCode.BadRequest, client.get("/update2/blob/${exe.uppercase()}").status)
        assertEquals(HttpStatusCode.BadRequest, client.get("/update2/blob/..%2F$exe").status)

        val patch = client.get("/update2/patch/$oldExe-$exe")
        assertEquals(HttpStatusCode.OK, patch.status)
        assertContentEquals("patch bytes".toByteArray(), patch.bodyAsBytes())
        assertEquals(HttpStatusCode.NotFound, client.get("/update2/patch/$olderExe-$exe").status)
        assertEquals(HttpStatusCode.BadRequest, client.get("/update2/patch/$oldExe").status)
        assertEquals(HttpStatusCode.BadRequest, client.get("/update2/patch/$oldExe-$exe-$exe").status)
    }
}
