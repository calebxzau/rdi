package calebxzhou.rdi.master.service.modpack

import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.model.McVersion
import calebxzhou.rdi.common.model.Mod
import calebxzhou.rdi.common.model.ModLoader
import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.master.service.CLIENT_ONLY_MARK_PREFIX

internal object ManagedKotlin {
    private fun release(version: String, id: String, sha1: String) = Mod(
        platform = "mr", projectId = "ordsPcFz", slug = "kotlin-for-forge",
        fileId = id, hash = sha1, side = Mod.Side.BOTH,
        downloadUrls = listOf("https://cdn.modrinth.com/data/ordsPcFz/versions/${id}/kotlinforforge-${version}-all.jar")
    )

    fun target(mc: McVersion, loader: ModLoader): Mod? = when (mc to loader) {
        McVersion.V201 to ModLoader.forge -> release("4.13.0", "mgARHmaN", "f751c96d858698ddf944cdf45badd0065ddf7e8d")
        McVersion.V211 to ModLoader.neoforge -> release("5.13.0", "9ZlVvei8", "b1d5563f4e3db9ec4a4a2b371560aa171d6de237")
        McVersion.V201 to ModLoader.Fabric -> Mod(
            platform = "mr", projectId = "Ha28R6CL", slug = "fabric-language-kotlin",
            fileId = "SKW1BTL3", hash = "f1d4ab6ecd54d9782521333a87eb50724ecb03e0", side = Mod.Side.BOTH,
            downloadUrls = listOf("https://cdn.modrinth.com/data/Ha28R6CL/versions/SKW1BTL3/fabric-language-kotlin-1.14.2%2Bkotlin.2.4.21.jar")
        )
        else -> null
    }

    fun matches(mod: Mod): Boolean =
        (mod.platform.equals("mr", true) && mod.projectId.trim() in setOf("ordsPcFz", "Ha28R6CL")) ||
            (mod.platform.equals("cf", true) && mod.projectId.trim() in setOf("351264", "308769")) ||
            mod.slug.trim().removePrefix(CLIENT_ONLY_MARK_PREFIX).lowercase() in setOf("kotlin-for-forge", "kotlinforforge", "fabric-language-kotlin")

    fun normalize(pack: Modpack, mods: List<Mod>): MutableList<Mod> {
        val target = target(pack.mcVer, pack.modloader) ?: return mods.toMutableList()
        return mods.filterNotTo(mutableListOf(), ::matches).apply { add(target) }
    }

    fun rejectChanges(pack: Modpack, mods: List<Mod>) {
        if (target(pack.mcVer, pack.modloader) != null && mods.any(::matches)) {
            throw RequestError("Kotlin运行库由RDI自动管理，无法单独添加、替换或停用")
        }
    }
}
