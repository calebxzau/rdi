package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.util.sha1
import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.master.net.param
import calebxzhou.rdi.master.net.response
import calebxzhou.rdi.master.service.UpdateService.mcCoreModFile
import io.ktor.http.*
import io.ktor.server.response.*
import io.ktor.server.routing.*
import calebxzau.rdi.server.http.respondRangeFile
import java.io.RandomAccessFile
import java.io.File

private val CLIENT_LIBS_DIR = File("client-libs").also { it.mkdirs() }

private val mcCoreFilePrefix = "rdi-5-mc-client"

internal val coreVersions = setOf("1.7.10-forge", "1.20.1-forge", "1.20.1-fabric", "1.21.1-neoforge")
private val legacyCoreVersions = setOf("1.19.2-forge", "1.18.2-forge", "1.16.5-forge", "1.12.2-cleanroom")
private val managedCorePaths = (coreVersions + legacyCoreVersions).map { "mods/$mcCoreFilePrefix-$it.jar" }.toSet() + "mods/rdi-core.jar"

internal fun isClientCore(path: String) = path.lowercase() in managedCorePaths

private fun Route.coreRoutes(root: File) {
    get("/mc/{ver}/manifest") {
        call.response.header(HttpHeaders.CacheControl, "no-store")
        val version = call.parameters["ver"].orEmpty()
        if (version !in coreVersions) return@get call.respond(HttpStatusCode.NotFound)
        val manifest = root.resolve("$version.json")
        if (!manifest.isFile) return@get call.respond(HttpStatusCode.NotFound)
        val json = try {
            manifest.readText()
        } catch (error: java.io.IOException) {
            call.application.environment.log.error("读取Core清单失败", error)
            return@get call.respond(HttpStatusCode.InternalServerError)
        }
        call.respondText(json, ContentType.Application.Json)
    }
    route("/mc/blob/{digest}") {
        suspend fun RoutingContext.download() {
            val digest = call.parameters["digest"].orEmpty()
            if (!LauncherReleaseStore.isSha1(digest)) return call.respond(HttpStatusCode.BadRequest)
            val file = root.resolve("blobs/$digest.jar.zst")
            if (!file.isFile) return call.respond(HttpStatusCode.NotFound)
            call.response.header(HttpHeaders.CacheControl, "public, max-age=31536000, immutable")
            call.respondRangeFile(file.length(), { RandomAccessFile(file, "r") }, digest) {}
        }
        get { download() }
        head { download() }
    }
}

fun Route.updateRoutes(clientLibs: File = CLIENT_LIBS_DIR) = route("/update") {
    coreRoutes(clientLibs.resolve("mc-core"))
    val updatersDir = clientLibs.resolve("updaters")
    val updaterWin = updatersDir.resolve("updater.exe.zst")
    val updaterWinHash = updatersDir.resolve("updater.exe.sha1")

    // Older clients may delete local libraries on a successful empty manifest.
    get("/ui/{path...}") {
        call.respondText(
            "旧版启动器已停止更新。若无法自动升级，请下载最新版并安装到原目录。",
            status = HttpStatusCode.Gone
        )
    }
    route("/script/{platform}") {
        suspend fun RoutingContext.requireNixScript(): File {
            when (param("platform")) {
                "linux-x64", "macos-arm64" -> Unit
                else -> throw RequestError("不支持的平台")
            }
            val script = clientLibs.resolve("scripts/rdi.sh")
            if (!script.isFile) throw RequestError("找不到启动脚本")
            return script
        }
        get {
            call.respondFile(requireNixScript())
        }
        get("/hash") {
            call.respondText("${requireNixScript().sha1}\n")
        }
    }
    get("/mc/{ver}/hash"){
        val jarFile = mcCoreModFile(clientLibs)
        response(data = jarFile.sha1)
    }

    get("/mc/{ver}"){
        val jarFile = mcCoreModFile(clientLibs)
        call.respondFile(jarFile)
    }
    route("/updater"){
        get {
            call.respondFile(updaterWin)
        }
        get("/hash"){
            val hash = updaterWinHash.readText().trim()
            if (hash.isBlank()) throw RequestError("updater hash为空")
            response(data = hash)
        }
    }
}



object UpdateService {
    suspend fun RoutingContext.mcCoreModFile(clientLibs: File): File {
        var ver = param("ver")
        //rdi 5.1x compatible
        if (ver in legacyCoreVersions) ver = "1.20.1-forge"
        val jarFile = clientLibs.resolve("$mcCoreFilePrefix-$ver.jar")
        if (!jarFile.exists()) throw RequestError("无此版本的MC核心库")
        return jarFile
    }
}

// J6b: Slint launcher updates (client/launcher/J6-PLAN.md section 4).
private val launcherReleaseStore = LauncherReleaseStore(CLIENT_LIBS_DIR.resolve("launcher"))

fun Route.launcherUpdateRoutes(store: LauncherReleaseStore = launcherReleaseStore) = route("/update2") {
    get("/{platform}/bootstrap/{digest}") {
        respondImmutable(store.bootstrap(call.parameters["platform"].orEmpty(), call.parameters["digest"].orEmpty()))
    }
    get("/{platform}/latest") {
        call.response.header(HttpHeaders.CacheControl, "no-cache")
        response(data = store.latest(param("platform")))
    }
    // Downloads answer with real status codes, so an error text is never saved as a file.
    get("/blob/{sha1}") {
        val sha1 = call.parameters["sha1"].orEmpty()
        if (!LauncherReleaseStore.isSha1(sha1)) {
            call.respondText("非法sha1", status = HttpStatusCode.BadRequest)
            return@get
        }
        respondImmutable(store.blob(sha1))
    }
    get("/patch/{pair}") {
        val (from, to) = call.parameters["pair"].orEmpty().split('-').takeIf { it.size == 2 } ?: listOf("", "")
        if (!LauncherReleaseStore.isSha1(from) || !LauncherReleaseStore.isSha1(to)) {
            call.respondText("非法sha1", status = HttpStatusCode.BadRequest)
            return@get
        }
        respondImmutable(store.patch(from, to))
    }
}

private suspend fun RoutingContext.respondImmutable(file: File?) {
    if (file == null) {
        call.respondText("无此文件", status = HttpStatusCode.NotFound)
        return
    }
    call.response.header(HttpHeaders.CacheControl, "public, max-age=31536000, immutable")
    call.respondFile(file)
}
