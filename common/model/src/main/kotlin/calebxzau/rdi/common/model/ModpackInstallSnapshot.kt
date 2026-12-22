package calebxzau.rdi.common.model

import calebxzhou.rdi.common.model.McVersion
import calebxzhou.rdi.common.model.Mod
import calebxzhou.rdi.common.model.ModLoader
import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.common.service.ModpackModProcessor
import kotlinx.serialization.Serializable
import java.security.MessageDigest

@Serializable
data class ModpackClientDeltaRequest(val sha1s: List<String>)

@Serializable
data class ModpackInstallSnapshot(
    val modpackId: String,
    val version: String,
    val status: Modpack.Status,
    val mcVer: McVersion,
    val modloader: ModLoader,
    val installRevision: String,
    val manifest: ModpackFileManifest,
    val mods: List<Mod>,
    val clientExtras: List<Content>,
    val publicationId: String? = null,
)

@Serializable
data class ModpackPublication(
    val modpackId: String,
    val version: String,
    val publicationId: String,
)

/** Historical hints only. Never authorize installation or blob access from this record. */
@Serializable
data class RetiredModpackVersion(
    val modpackId: String,
    val version: String,
    val snapshot: ModpackInstallSnapshot?,
    val fallbackMods: List<Mod> = emptyList(),
)

private fun String.revisionHash(): String =
    MessageDigest.getInstance("SHA-1").digest(encodeToByteArray()).toHexString()

fun ModpackFileManifest.contentRevision(): String = buildString {
    append("RDI-PACK-MANIFEST-V2\u0000")
    append(modpackId).append(version).append(emptyClientPack)
    append(clientArchiveSize ?: -1).append(clientArchiveSha1.orEmpty())
    for (entry in files.sortedBy { it.path }) {
        append(entry.path).append('\u0000').append(entry.size).append('\u0000')
        append(entry.sha1).append('\u0000').append(entry.side?.name.orEmpty()).append('\n')
    }
}.revisionHash()

// UTF-8 byte lengths delimit fields. Sort the encoded rows by UTF-16 code units on both platforms.
// Download URLs are transport hints and do not change installed bytes.
private fun row(vararg fields: String) = buildString {
    for (field in fields) append(field.encodeToByteArray().size).append(':').append(field)
}

fun installRevision(manifestRevision: String, loader: ModLoader, mods: List<Mod>, extras: List<Content>): String {
    val scoped = if (mods.any { it.clientOnlyOverride || it.clientOverrideReplaced }) {
        ModpackModProcessor.processMods(mods.map { it.copy() }, loader)
    } else mods
    return buildString {
        append("RDI-PACK-INSTALL-V1\u0000").append(manifestRevision)
        scoped.filter { it.side == Mod.Side.CLIENT || it.side == Mod.Side.BOTH }.map {
            row("mod", it.platform, it.projectId, it.fileId, it.hash, it.slug, it.side.name)
        }.sorted().forEach { append(it) }
        extras.map {
            row("extra", it.path.orEmpty(), it.platform.name, it.type.name, it.projectId, it.fileId,
                it.hash, it.slug, it.side.name, it.required.toString())
        }.sorted().forEach { append(it) }
    }.revisionHash()
}
