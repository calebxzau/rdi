package calebxzhou.rdi.master.service.modpack

import calebxzhou.rdi.common.model.Host
import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.master.DB
import com.mongodb.client.model.Filters.and
import com.mongodb.client.model.Filters.eq
import com.mongodb.client.model.Filters.exists
import com.mongodb.client.model.Updates.combine
import com.mongodb.client.model.Updates.set
import kotlinx.coroutines.flow.first
import org.bson.Document
import org.bson.json.JsonMode
import org.bson.json.JsonWriterSettings
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardOpenOption.CREATE_NEW

/** Offline maintenance only. Compare the original BSON arrays, including absent fields and legacy defaults. */
internal suspend fun migrateKotlinMods(backup: Path?) {
    val packs = DB.getCollection<Modpack>("modpack")
    val hosts = DB.getCollection<Host>("host")
    val prepared = mutableSetOf<String>()
    val json = JsonWriterSettings.builder().outputMode(JsonMode.EXTENDED).build()
    var versions = 0
    var rooms = 0
    backup?.let { Files.newBufferedWriter(it, CREATE_NEW) }.use { out ->
        fun save(collection: String, original: Document) {
            out?.write(Document("collection", collection).append("before", original).toJson(json))
            out?.newLine()
            out?.flush()
        }
        packs.find().collect { pack ->
            val target = ManagedKotlin.target(pack.mcVer, pack.modloader) ?: return@collect
            val id = eq("_id", pack._id)
            val original = DB.getCollection<Document>("modpack").find(id).first()
            // Read the typed snapshot after the raw one. Refuse concurrent changes before updating.
            val current = packs.find(id).first()
            check(current.mcVer == pack.mcVer && current.modloader == pack.modloader)
            val changes = current.versions.flatMapIndexed { index, version ->
                if (version.mods.filter(ManagedKotlin::matches) == listOf(target)) return@flatMapIndexed emptyList()
                versions++
                println("整合包 ${pack._id} ${pack.name} ${version.name} -> ${target.fileId}")
                val mods = ManagedKotlin.normalize(pack, version.mods).sortedBy { it.slug.lowercase() }
                listOf(set("versions.${index}.mods", mods), set("versions.${index}.time", System.currentTimeMillis()))
            }
            if (out != null) {
                if (prepared.add(target.hash)) ModpackVersionService.prepareServerMod(target)
                if (changes.isNotEmpty()) {
                    save("modpack", original)
                    val filter = and(id, eq("versions", original["versions"]), eq("mcVer", pack.mcVer), eq("modloader", pack.modloader))
                    check(packs.updateOne(filter, combine(changes)).matchedCount == 1L) { "整合包${pack._id}已变化，请重新预览" }
                }
            }
            DB.getCollection<Document>("host").find(eq("modpackId", pack._id)).collect hostLoop@{ raw ->
                val hostId = eq("_id", raw["_id"])
                val host = hosts.find(hostId).first()
                check(host.modpackId == pack._id)
                val extra = host.extraMods.filterNot(ManagedKotlin::matches)
                val disabled = host.disabledMods.filterNot(ManagedKotlin::matches)
                if (extra == host.extraMods && disabled == host.disabledMods) return@hostLoop
                rooms++
                println("房间 ${host._id} ${host.name} 清理Kotlin运行库附加和停用记录")
                if (out != null) {
                    save("host", raw)
                    fun unchanged(key: String) = if (raw.containsKey(key)) eq(key, raw[key]) else exists(key, false)
                    val filter = and(hostId, eq("modpackId", pack._id), unchanged("extraMods"), unchanged("disabledMods"))
                    val update = combine(set("extraMods", extra), set("disabledMods", disabled))
                    check(hosts.updateOne(filter, update).matchedCount == 1L) { "房间${host._id}已变化，请重新预览" }
                }
            }
        }
    }
    println("Kotlin运行库 ${if (backup == null) "预览" else "迁移完成"}，整合包版本${versions}个，房间${rooms}个")
}
