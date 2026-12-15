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
 * `rdi-release publish` writes this tree; see `client/launcher/J6-PLAN.md` section 4.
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

    enum class Platform(
        val id: String,
        val launcherEntry: String,
        val installFolderFiles: Set<String>,
    ) {
        WindowsX64("windows-x64", "start.exe", setOf("start.exe", "dxcompiler.dll", "LICENSE-LLVM.txt")),
        LinuxX64("linux-x64", "start", setOf("start")),
        MacosArm64("macos-arm64", "start", setOf("start")),
        ;

        companion object {
            fun fromId(id: String): Platform? = entries.firstOrNull { it.id == id }
        }
    }

    /**
     * The manifest `latest.txt` names. A release whose blobs are not all on disk is refused, so a
     * half-finished upload is never offered; a missing patch is only left out, because the
     * launcher then downloads the whole file.
     */
    // N4 uses the original portable archive. Keep it outside the managed blob/patch sets.
    fun bootstrap(platform: String, digest: String): File? {
        if (platform != Platform.LinuxX64.id && platform != Platform.MacosArm64.id) return null
        if (!Regex("[0-9a-f]{64}").matches(digest)) return null
        return rootDir.resolve("bootstrap/$platform/${digest}.tar.gz").takeIf { it.isFile }
    }

    fun latest(rawPlatform: String): Manifest {
        val platform = validatePlatform(rawPlatform)
        val platformDir = rootDir.resolve(platform.id)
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
        const val LAUNCHER_SLOT = "launcher"
        const val LATEST_FILE_NAME = "latest.txt"
        const val BLOBS_DIR = "blobs"
        const val PATCHES_DIR = "patches"

        /** Files and folders under `runtime/` that belong to the launcher's updater, not to a release. */
        private val updaterOwned = setOf("installed.json", "update-pending.json", "update-skip.json", ".staging")

        private val versionPattern = Regex("^[0-9]+(\\.[0-9]+)*$")
        private val sha1Pattern = Regex("^[0-9a-f]{40}$")
        private val slotPattern = Regex("^[a-z0-9]+(-[a-z0-9]+)*$")

        /** Lower-case hex only, so one file never has two names. */
        fun isSha1(value: String): Boolean = sha1Pattern.matches(value)

        /**
         * Allowed release paths for [platform]: the platform's install-root files, or a managed
         * file under `runtime/` that is not updater internal state, hidden, or a backup/partial file.
         */
        fun isAllowedPath(platform: Platform, path: String): Boolean {
            if (path in platform.installFolderFiles) return true
            val rest = path.removePrefix("runtime/")
            if (rest == path) return false
            val segments = rest.split('/')
            val firstLower = segments.first().lowercase()
            if (firstLower in updaterOwned || firstLower.startsWith('.') || firstLower.startsWith("update-")) {
                return false
            }
            return segments.all { isSafeSegment(it) && !isInternalArtifactName(it) }
        }

        fun isAllowedPath(platformId: String, path: String): Boolean {
            val platform = Platform.fromId(platformId) ?: return false
            return isAllowedPath(platform, path)
        }

        /** Windows-x64 allowed path check; kept for existing callers. */
        fun isAllowedPath(path: String): Boolean = isAllowedPath(Platform.WindowsX64, path)

        private fun isInternalArtifactName(segment: String): Boolean {
            val lower = segment.lowercase()
            return lower.endsWith(".partial") ||
                lower.endsWith(".old") ||
                lower.endsWith(".bak") ||
                lower.contains(".old-") ||
                lower.contains(".failed-")
        }

        private fun isSafeSegment(segment: String): Boolean =
            segment.isNotEmpty() && segment != "." && segment != ".." &&
                segment.trim() == segment && !segment.endsWith('.') &&
                segment.none { it.isISOControl() || it in "\\/:*?\"<>|" }

        private fun validatePlatform(platform: String): Platform =
            Platform.fromId(platform) ?: throw RequestError("不支持的平台")

        private fun validateVersion(version: String): String {
            if (!versionPattern.matches(version)) throw RequestError("非法启动器版本")
            return version
        }

        private fun validateManifest(manifest: Manifest, platform: Platform, version: String) {
            fun invalid(reason: String): Nothing {
                logger.error { "启动器版本清单${platform.id}/$version 无效: $reason" }
                throw RequestError("启动器版本清单无效: $version")
            }
            if (manifest.schema != SCHEMA) invalid("schema ${manifest.schema}")
            if (manifest.version != version) invalid("version ${manifest.version}")
            if (manifest.platform != platform.id) invalid("platform ${manifest.platform}")
            val entry = platform.launcherEntry
            var hasLauncher = false
            val paths = HashSet<String>()
            val slots = HashSet<String>()
            for (file in manifest.files) {
                if (!isAllowedPath(platform, file.path)) invalid("path ${file.path}")
                // File names are compared case-insensitively so Windows/macOS never collide.
                if (!paths.add(file.path.lowercase())) invalid("重复的path ${file.path}")
                if (!slotPattern.matches(file.slot) || !slots.add(file.slot)) invalid("slot ${file.slot}")
                if (!isSha1(file.sha1)) invalid("sha1 ${file.path}")
                if (file.size < 0 || file.zstSize <= 0) invalid("size ${file.path}")
                if (file.path == entry) {
                    if (file.slot != LAUNCHER_SLOT) invalid("launcher slot ${file.slot}")
                    hasLauncher = true
                } else if (file.slot == LAUNCHER_SLOT) {
                    invalid("unexpected launcher slot on ${file.path}")
                }
                val froms = HashSet<String>()
                for (patch in file.patches) {
                    if (!isSha1(patch.from) || patch.from == file.sha1 || !froms.add(patch.from)) {
                        invalid("patch ${file.path} ${patch.from}")
                    }
                    if (patch.size <= 0) invalid("patch size ${file.path}")
                }
            }
            if (!hasLauncher) invalid("没有$entry")
        }
    }
}
