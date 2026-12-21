package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.DL_MOD_DIR
import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.master.DL_MODS_CLIENT_DIR
import calebxzhou.rdi.master.net.param
import io.ktor.http.HttpStatusCode
import io.ktor.server.response.respond
import io.ktor.server.application.ApplicationCall
import io.ktor.server.routing.RoutingContext
import io.ktor.server.routing.head
import calebxzau.rdi.server.http.respondRangeFile
import java.io.File
import java.io.RandomAccessFile
import java.nio.file.Files
import java.nio.file.attribute.BasicFileAttributes
import io.ktor.server.routing.Route
import io.ktor.server.routing.get
import io.ktor.server.routing.route

fun Route.modFileRoutes() = route("/mod") {
    suspend fun RoutingContext.download() {
        val player = call.player()

        val filename = param("filename").trim()
        if (
            filename.isBlank() ||
            filename.contains("..") ||
            filename.contains("/") ||
            filename.contains("\\") ||
            !filename.endsWith(".jar", ignoreCase = true)
        ) {
            throw RequestError("非法文件名")
        }

        val file = ModStorage.findDownloadFile(filename, DL_MOD_DIR, DL_MODS_CLIENT_DIR).getOrThrow()
        if (file == null) {
            call.respond(HttpStatusCode.NotFound)
            return
        }

        call.respondModFile(file) { DownloadQuotaService.reserve(player._id, it) }
    }
    get("/download/{filename}") { download() }
    head("/download/{filename}") { download() }
}

internal suspend fun ApplicationCall.respondModFile(file: File, reserve: suspend (Long) -> Unit) {
    // Mod filenames carry a content fingerprint. Include replacement metadata without rehashing each piece.
    val attrs = Files.readAttributes(file.toPath(), BasicFileAttributes::class.java)
    val version = "${file.name}|${attrs.fileKey()}|${attrs.size()}|${attrs.lastModifiedTime()}"
    val tag = java.util.HexFormat.of().formatHex(java.security.MessageDigest.getInstance("SHA-256").digest(version.toByteArray()))
    respondRangeFile(attrs.size(), { RandomAccessFile(file, "r") }, tag, chargeSingleByte = true, reserve = reserve)
}
