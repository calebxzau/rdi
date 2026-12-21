package calebxzhou.rdi.common.model

import kotlinx.serialization.Serializable

/** Results preserve input order, including duplicates. A missing match occupies a null slot. */
@Serializable
data class ModSideQuery(
    val mcVer: McVersion,
    val modLoader: ModLoader,
    val mods: List<Key>
) {
    @Serializable
    data class Key(
        val platform: String,
        val projectId: String? = null,
        val fileId: String? = null,
        val slug: String? = null,
        val hash: String? = null
    )
}

@Serializable
data class ModSideCounts(val client: Int, val server: Int, val both: Int)

@Serializable
data class ModSideResult(
    val file: ModSideCounts? = null,
    val project: ModSideCounts? = null,
    val slug: ModSideCounts? = null
)
