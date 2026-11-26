package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.serdesJson
import io.github.oshai.kotlinlogging.KotlinLogging
import kotlinx.serialization.Serializable
import java.io.File

/**
 * J6b: releases of the Slint launcher, served under `/update2`, laid out as:
 *
 * ```text
 * <rootDir>/{platform}/latest.txt         the version players get, one line
 * <rootDir>/{platform}/{version}.json     every file of that version
 * <rootDir>/blobs/{sha1}.zst              a whole file, zstd-compressed
 * <rootDir>/patches/{from}-{to}.zst       file `to` as zstd --patch-from against file `from`
 * ```
 *
 * Blobs and patches are named by content, never change, and are shared by every platform.
 * `rdi-release publish` writes this tree; see `client/slint-proto/J6-PLAN.md` section 4.
 */
class LauncherReleaseStore(private val rootDir: File) {
    @Serializable
    data class Manifest(
        val schema: Int,
        val version: String,
        val platform: String,
        val files: List<ManifestFile>,
    )

    @Serializable
    data class ManifestFile(
        /** Relative to the install folder, with `/`. */
        val path: String,
        /** A stable name across versions; `installed.json` on the player's side uses the same. */
        val slot: String,
        val sha1: String,
        val size: Long,
        val zstSize: Long,
        val patches: List<Patch>,
    )

    @Serializable
    data class Patch(val from: String, val size: Long)

    /**
     * The manifest `latest.txt` names. A release whose blobs are not all on disk is refused, so a
     * half-finished upload is never offered; a missing patch is only left out, because the
     * launcher then downloads the whole file.
     */
    fun latest(rawPlatform: String): Manifest {
        val platform = validatePlatform(rawPlatform)
        val platformDir = rootDir.resolve(platform)
        val latestFile = platformDir.resolve(LATEST_FILE_NAME)
        if (!latestFile.isFile) throw RequestError("该平台暂无启动器版本")
        val version = validateVersion(latestFile.readText().trim())
        val manifestFile = platformDir.resolve("$version.json")
        if (!manifestFile.isFile) throw RequestError("找不到启动器版本清单: $version")
        val manifest = runCatching {
            serdesJson.decodeFromString<Manifest>(manifestFile.readText())
        }.getOrElse { exception ->
            logger.error(exception) { "启动器版本清单格式错误: ${manifestFile.path}" }
            throw RequestError("启动器版本清单格式错误: $version", exception)
        }
        validateManifest(manifest, platform, version)
        val missing = manifest.files.filter { !blobFile(it.sha1).isFile }
        if (missing.isNotEmpty()) {
            logger.error { "启动器版本$version 缺少文件: ${missing.joinToString { "${it.path} ${it.sha1}" }}" }
            throw RequestError("启动器版本${version}的文件还没有上传完整")
        }
        return manifest.copy(
            files = manifest.files.map { file ->
                file.copy(patches = file.patches.filter { patchFile(it.from, file.sha1).isFile })
            }
        )
    }

    /** The blob of [sha1], or null when it is not on disk. [sha1] must pass [isSha1]. */
    fun blob(sha1: String): File? {
        require(isSha1(sha1)) { "非法sha1" }
        return blobFile(sha1).takeIf { it.isFile }
    }

    /** The patch from [from] to [to], or null when it is not on disk. Both must pass [isSha1]. */
    fun patch(from: String, to: String): File? {
        require(isSha1(from) && isSha1(to)) { "非法sha1" }
        return patchFile(from, to).takeIf { it.isFile }
    }

    private fun blobFile(sha1: String) = rootDir.resolve(BLOBS_DIR).resolve("$sha1.zst")

    private fun patchFile(from: String, to: String) = rootDir.resolve(PATCHES_DIR).resolve("$from-$to.zst")

    companion object {
        private val logger = KotlinLogging.logger {}

        const val SCHEMA = 1
        const val LATEST_FILE_NAME = "latest.txt"
        const val BLOBS_DIR = "blobs"
        const val PATCHES_DIR = "patches"

        /** Files outside `runtime/` that a release may write, next to the exe. */
        private val installFolderFiles = setOf("start.exe", "dxcompiler.dll", "LICENSE-LLVM.txt")

        /** Files and folders under `runtime/` that belong to the launcher's updater, not to a release. */
        private val updaterOwned = setOf("installed.json", "update-pending.json", "update-skip.json", ".staging")

        private val versionPattern = Regex("^[A-Za-z0-9][A-Za-z0-9._-]*$")
        private val platformPattern = Regex("^[a-z0-9]+(-[a-z0-9]+)*$")
        private val sha1Pattern = Regex("^[0-9a-f]{40}$")
        private val slotPattern = Regex("^[a-z0-9]+(-[a-z0-9]+)*$")

        /** Lower-case hex only, so one file never has two names. */
        fun isSha1(value: String): Boolean = sha1Pattern.matches(value)

        /**
         * `start.exe`, `dxcompiler.dll`, `LICENSE-LLVM.txt`, or a file under `runtime/` that is not
         * the updater's own. No `..`, absolute paths, backslashes or names Windows cannot hold.
         */
        fun isAllowedPath(path: String): Boolean {
            if (path in installFolderFiles) return true
            val rest = path.removePrefix("runtime/")
            if (rest == path) return false
            val segments = rest.split('/')
            if (segments.first() in updaterOwned) return false
            return segments.all(::isSafeSegment)
        }

        private fun isSafeSegment(segment: String): Boolean =
            segment.isNotEmpty() && segment != "." && segment != ".." &&
                segment.trim() == segment && !segment.endsWith('.') &&
                segment.none { it.isISOControl() || it in "\\/:*?\"<>|" }

        private fun validatePlatform(platform: String): String {
            if (!platformPattern.matches(platform)) throw RequestError("不支持的平台")
            return platform
        }

        private fun validateVersion(version: String): String {
            if (!versionPattern.matches(version)) throw RequestError("非法启动器版本")
            return version
        }

        private fun validateManifest(manifest: Manifest, platform: String, version: String) {
            fun invalid(reason: String): Nothing {
                logger.error { "启动器版本清单$platform/$version 无效: $reason" }
                throw RequestError("启动器版本清单无效: $version")
            }
            if (manifest.schema != SCHEMA) invalid("schema ${manifest.schema}")
            if (manifest.version != version) invalid("version ${manifest.version}")
            if (manifest.platform != platform) invalid("platform ${manifest.platform}")
            if (manifest.files.none { it.path == "start.exe" }) invalid("没有start.exe")
            val paths = HashSet<String>()
            val slots = HashSet<String>()
            for (file in manifest.files) {
                if (!isAllowedPath(file.path)) invalid("path ${file.path}")
                // Windows file names ignore case.
                if (!paths.add(file.path.lowercase())) invalid("重复的path ${file.path}")
                if (!slotPattern.matches(file.slot) || !slots.add(file.slot)) invalid("slot ${file.slot}")
                if (!isSha1(file.sha1)) invalid("sha1 ${file.path}")
                if (file.size < 0 || file.zstSize <= 0) invalid("size ${file.path}")
                val froms = HashSet<String>()
                for (patch in file.patches) {
                    if (!isSha1(patch.from) || patch.from == file.sha1 || !froms.add(patch.from)) {
                        invalid("patch ${file.path} ${patch.from}")
                    }
                    if (patch.size <= 0) invalid("patch size ${file.path}")
                }
            }
        }
    }
}
