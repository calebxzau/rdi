package calebxzhou.rdi.master.service.modpack

import calebxzhou.rdi.common.model.Mod
import calebxzhou.rdi.common.model.ModSideCounts
import calebxzhou.rdi.common.model.ModSideQuery
import calebxzhou.rdi.common.model.ModSideResult
import calebxzhou.rdi.master.exception.ParamError
import com.mongodb.client.model.Aggregates
import com.mongodb.client.model.Filters
import com.mongodb.client.model.Projections
import org.bson.Document
import org.bson.conversions.Bson

/** Published sides are observations. Only the launcher has the player's actual join-test results. */
internal object ModpackSideQueryService {
    private const val MAX_BATCH = 512

    private fun ModSideQuery.Key.normalized(): ModSideQuery.Key {
        fun String?.field() = this?.trim()?.takeIf { it.isNotEmpty() }
        val key = ModSideQuery.Key(
            platform.trim().lowercase(), projectId.field(), fileId.field(), slug.field()?.lowercase(), hash.field()?.lowercase()
        )
        if (key.platform !in setOf("cf", "mr", "github") ||
            listOfNotNull(key.projectId, key.fileId, key.slug, key.hash).any { it.length > 256 } ||
            (key.projectId == null && key.slug == null) ||
            (key.fileId == null && key.hash != null)
        ) throw ParamError("Mod分端查询需要有效的平台、项目编号或slug，按哈希查询时需提供文件编号")
        return if (key.projectId != null) key.copy(slug = null) else key
    }

    private fun pipeline(query: ModSideQuery, keys: List<ModSideQuery.Key>): List<Bson> {
        val projects = keys.mapNotNull { it.projectId }.distinct()
        val slugs = keys.filter { it.projectId == null }.mapNotNull { it.slug }.distinct()
        // Slugs are case insensitive. Project ids (especially Modrinth ids) are case sensitive.
        val filter = Filters.and(buildList {
            add(Filters.eq("mcVer", query.mcVer))
            add(Filters.eq("modloader", query.modLoader))
            if (slugs.isEmpty()) add(Filters.`in`("versions.mods.projectId", projects))
        })
        // Keep upload order and project only the fields needed for votes.
        val columns = listOf("platform", "projectId", "fileId", "hash", "slug", "side", "clientOnlyOverride", "clientOverrideReplaced")
        val versions = Document("\$filter", Document("input", "\$versions")
            .append("cond", Document("\$eq", listOf("\$\$this.status", "OK"))))
        fun member(field: Any, values: List<String>) =
            Document("\$in", listOf(field, Document("\$literal", values)))
        val selectors = buildList {
            if (projects.isNotEmpty()) add(member("\$\$this.projectId", projects))
            if (slugs.isNotEmpty()) add(member(Document("\$toLower", "\$\$this.slug"), slugs))
        }
        val mods = Document("\$filter", Document("input", "\$\$v.mods")
            .append("cond", Document("\$or", selectors)))
        return listOf(
            Aggregates.match(filter),
            Aggregates.project(Projections.include(columns.map { "versions.mods.$it" } + "versions.status")),
            Aggregates.project(Document("matches", Document("\$map",
                Document("input", versions).append("as", "v").append("in", mods))))
        )
    }

    private class Counts {
        var client = 0
        var server = 0
        var both = 0

        fun vote(side: Mod.Side) {
            when (side) {
                Mod.Side.CLIENT -> client++
                Mod.Side.SERVER -> server++
                Mod.Side.BOTH -> both++
                Mod.Side.UNKNOWN -> Unit
            }
        }

        fun result() = ModSideCounts(client, server, both)
    }

    /** One projected document per pack. Each requested key gets the latest eligible vote in that pack. */
    internal class Votes(keys: List<ModSideQuery.Key>) {
        private val requested = keys.toSet()
        private val totals = mutableMapOf<ModSideQuery.Key, Counts>()

        fun add(pack: Document) {
            val seen = mutableSetOf<ModSideQuery.Key>()
            fun vote(key: ModSideQuery.Key, side: Mod.Side) {
                if (key in requested && seen.add(key)) totals.getOrPut(key, ::Counts).vote(side)
            }
            for (version in pack.getList("matches", List::class.java).orEmpty().asReversed()) {
                for (entry in version.orEmpty()) {
                    val m = entry as? Document ?: continue
                    if (m["clientOnlyOverride"] == true || m["clientOverrideReplaced"] == true) continue
                    val platform = m.getString("platform")?.trim()?.lowercase() ?: continue
                    val project = m.getString("projectId")?.trim()?.takeIf { it.isNotEmpty() } ?: continue
                    val file = m.getString("fileId")?.trim()?.takeIf { it.isNotEmpty() } ?: continue
                    val side = when (m.getString("side")) {
                        "CLIENT" -> Mod.Side.CLIENT
                        "SERVER" -> Mod.Side.SERVER
                        "BOTH" -> Mod.Side.BOTH
                        else -> continue
                    }
                    val hash = m.getString("hash")?.trim()?.lowercase()
                    fun count(key: ModSideQuery.Key) {
                        vote(key, side)
                        vote(key.copy(fileId = file), side)
                        if (hash != null) vote(key.copy(fileId = file, hash = hash), side)
                    }
                    count(ModSideQuery.Key(platform, project))
                    m.getString("slug")?.let { count(ModSideQuery.Key(platform, slug = it.lowercase())) }
                }
            }
        }

        fun result(key: ModSideQuery.Key): ModSideCounts? = totals[key]?.result()
    }

    suspend fun query(query: ModSideQuery): List<ModSideResult?> {
        if (query.mods.size > MAX_BATCH) throw ParamError("每次最多查询${MAX_BATCH}个Mod")
        if (query.mods.isEmpty()) return emptyList()
        val keys = query.mods.map { it.normalized() }
        val unique = keys.distinct()
        val votes = Votes(unique + unique.filter { it.fileId != null }.map { it.copy(fileId = null, hash = null) })
        ModpackServiceKernel.dbcl.aggregate<Document>(pipeline(query, unique)).collect { votes.add(it) }
        return keys.map { key ->
            val file = if (key.fileId != null) votes.result(key) else null
            val project = if (key.projectId != null) votes.result(key.copy(fileId = null, hash = null)) else null
            val slug = if (key.slug != null) votes.result(key.copy(fileId = null, hash = null)) else null
            if (file == null && project == null && slug == null) null else ModSideResult(file, project, slug)
        }
    }
}
