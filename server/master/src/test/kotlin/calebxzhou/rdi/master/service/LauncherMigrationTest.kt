package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.util.sha1
import io.ktor.client.request.get
import io.ktor.client.request.post
import io.ktor.client.request.bearerAuth
import io.ktor.client.request.setBody
import io.ktor.server.auth.Authentication
import calebxzau.rdi.server.account.accountJwt
import calebxzau.rdi.server.account.TestAccountJwt
import io.ktor.client.request.head
import io.ktor.client.request.header
import io.ktor.client.statement.bodyAsBytes
import io.ktor.client.statement.bodyAsText
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.install
import io.ktor.server.plugins.statuspages.StatusPages
import io.ktor.server.response.respondText
import io.ktor.server.routing.routing
import io.ktor.server.testing.testApplication
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.nio.file.Files
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class LauncherMigrationTest {
    private val libs = Files.createTempDirectory("launcher-migration").toFile()

    @AfterTest
    fun cleanUp() {
        libs.deleteRecursively()
    }

    @Test
    fun `old login only offers an upgrade and account writes are closed`() = testApplication {
        application {
            install(Authentication) { accountJwt(TestAccountJwt.verifier()) { error("Unexpected account lookup") } }
            routing { playerRoutes() }
        }
        val login = client.post("/player/login") {
            bearerAuth("expired")
            setBody("unparseable request")
        }
        assertEquals(HttpStatusCode.OK, login.status)
        assertEquals(null, login.headers["jwt"])
        assertEquals(null, login.headers["Location"])
        assertEquals(
            """{"code":-1,"msg":"当前启动器版本过旧，请等待更新完成后重启启动器。若无法自动更新，请下载最新版覆盖安装到原目录。","data":null}""",
            login.bodyAsText(),
        )
        for (route in listOf("jwt", "dm-ticket", "register", "reset-pwd/msa", "bind-ms", "skin")) {
            assertEquals(HttpStatusCode.NotFound, client.post("/player/$route").status)
        }
    }

    @Test
    fun coreManifestAndRange() = testApplication {
        val root = libs.resolve("mc-core")
        val digest = "a".repeat(40)
        val blob = "/update/mc/blob/$digest"
        root.resolve("blobs").mkdirs()
        root.resolve("blobs/$digest.jar.zst").writeText("abcdef")
        root.resolve("1.7.10-forge.json").writeText("{}")
        application { routing { updateRoutes(libs) } }
        val manifest = client.get("/update/mc/1.7.10-forge/manifest")
        assertEquals("{}", manifest.bodyAsText())
        assertEquals("no-store", manifest.headers["Cache-Control"])
        assertEquals(HttpStatusCode.NotFound, client.get("/update/mc/1.20.1-forge/manifest").status)
        assertEquals(HttpStatusCode.NotFound, client.get(blob.replace(digest, "b".repeat(40))).status)
        assertEquals(HttpStatusCode.BadRequest, client.get("/update/mc/blob/bad").status)
        assertEquals("6", client.head(blob).headers["Content-Length"])
        val range = client.get(blob) { header("Range", "bytes=1-3") }
        assertEquals(HttpStatusCode.PartialContent, range.status)
        assertEquals("bcd", range.bodyAsText())
        assertEquals("public, max-age=31536000, immutable", range.headers["Cache-Control"])
        assertEquals(HttpStatusCode.RequestedRangeNotSatisfiable, client.get(blob) { header("Range", "bytes=7-") }.status)
    }

    @Test
    fun `retired library requests never return a successful empty manifest`() = testApplication {
        application { routing { updateRoutes(libs) } }
        val paths = listOf("ver", "libs", "libs/6.7.15", "lib/rdi-ui.jar", "lib/6.7.15/rdi-ui.jar")
        for (prefix in listOf("", "p/linux-x64/", "p/macos-arm64/")) {
            for (path in paths) {
                for (query in listOf("", "?format=text")) {
                    val response = client.get("/update/ui/$prefix$path$query")
                    assertEquals(HttpStatusCode.Gone, response.status)
                    assertTrue(response.bodyAsText().contains("下载最新版"))
                }
            }
        }
        assertFalse(libs.resolve("ui").exists())
    }

    @Test
    fun `Windows updater and legacy core downloads work without Compose`() = testApplication {
        val updaters = libs.resolve("updaters").apply { mkdirs() }
        val hash = "b".repeat(40)
        updaters.resolve("updater.exe.sha1").writeText("$hash\n")
        val blob = byteArrayOf(0, 1, -1)
        updaters.resolve("updater.exe.zst").writeBytes(blob)
        val core = libs.resolve("rdi-5-mc-client-1.20.1-forge.jar").apply { writeText("core") }
        application { routing { updateRoutes(libs) } }

        suspend fun data(path: String) =
            Json.parseToJsonElement(client.get(path).bodyAsText()).jsonObject.getValue("data").jsonPrimitive.content

        assertEquals(hash, data("/update/updater/hash"))
        assertContentEquals(blob, client.get("/update/updater").bodyAsBytes())
        assertContentEquals(blob, client.get("/update/updater") { bearerAuth("expired") }.bodyAsBytes())
        assertEquals(core.sha1, data("/update/mc/1.19.2-forge/hash"))
        assertEquals("core", client.get("/update/mc/1.19.2-forge").bodyAsText())
    }

    @Test
    fun `scripts remain available only for supported Unix platforms`() = testApplication {
        val script = libs.resolve("scripts/rdi.sh").apply {
            parentFile.mkdirs()
            writeText("#!/bin/sh\n")
        }
        application {
            install(StatusPages) {
                exception<RequestError> { call, _ -> call.respondText("invalid", status = HttpStatusCode.BadRequest) }
            }
            routing { updateRoutes(libs) }
        }
        for (platform in listOf("linux-x64", "macos-arm64")) {
            assertEquals(script.readText(), client.get("/update/script/$platform").bodyAsText())
            assertEquals(script.sha1, client.get("/update/script/$platform/hash").bodyAsText().trim())
        }
        for (platform in listOf("windows-x64", "linux-arm64", "macos-x64")) {
            for (suffix in listOf("", "/hash")) {
                assertEquals(HttpStatusCode.BadRequest, client.get("/update/script/$platform$suffix").status)
            }
        }
    }
}
