package calebxzhou.rdi.master.service.modpack

import calebxzhou.rdi.common.model.Mod
import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.master.DB
import com.mongodb.client.model.Filters.eq
import com.mongodb.client.model.Updates.set
import org.bson.BsonArray
import org.bson.BsonDocument
import org.bson.BsonDocumentReader
import org.bson.codecs.DecoderContext
import java.nio.file.Path

private fun BsonDocument.project(vararg keys: String) = BsonDocument().also { out ->
    keys.forEach { key -> this[key]?.let { out[key] = it } }
}

private inline fun <reified T> BsonDocument.decode(): T =
    DB.codecRegistry.get(T::class.java).decode(BsonDocumentReader(this), DecoderContext.builder().build())

// Retain the original BSON for other mods, including fields unknown to this Master.
private fun BsonArray.withoutKotlin() = BsonArray(filterNot { ManagedKotlin.matches(it.asDocument().decode<Mod>()) })

// Runtime maintenance must preserve the author's version timestamp and other metadata.
internal fun BsonDocument.migrateKotlinProvider(managed: BsonDocument) {
    val mods = getArray("mods", BsonArray()).withoutKotlin()
    mods.add(managed)
    this["mods"] = BsonArray(mods.sortedBy { it.asDocument().getString("slug").value.lowercase() })
}

/** Offline maintenance only. Finish and verify the backup before updating any document. */
internal suspend fun migrateKotlinMods(backup: Path?) {
    val packs = DB.getCollection<BsonDocument>("modpack")
    val hosts = DB.getCollection<BsonDocument>("host")
    val targets = linkedSetOf<Mod>()
    val changes = mutableListOf<KotlinModChange>()
    var versions = 0
    var rooms = 0
    packs.find().collect { raw ->
        val pack = raw.decode<Modpack>()
        val target = ManagedKotlin.target(pack.mcVer, pack.modloader) ?: return@collect
        targets += target
        val before = raw.project("_id", "mcVer", "modloader", "versions")
        val after = before.clone()
        val managed = set("mod", target).toBsonDocument(BsonDocument::class.java, DB.codecRegistry).getDocument("\$set").getDocument("mod")
        pack.versions.forEachIndexed { index, version ->
            val old = version.mods.filter(ManagedKotlin::matches)
            if (old == listOf(target)) return@forEachIndexed
            after.getArray("versions")[index].asDocument().migrateKotlinProvider(managed)
            versions++
            println("整合包 ${pack._id} ${pack.name} ${version.name} -> ${target.fileId} ${if (old.isEmpty()) "添加" else "替换"}")
        }
        if (before != after) changes += KotlinModChange("modpack", before, after)

        hosts.find(eq("modpackId", pack._id)).collect { host ->
            val original = host.project("_id", "modpackId", "extraMods", "disabledMods")
            val updated = original.clone()
            for (key in listOf("extraMods", "disabledMods")) {
                if (original.containsKey(key)) updated[key] = original.getArray(key).withoutKotlin()
            }
            if (original != updated) {
                changes += KotlinModChange("host", original, updated)
                rooms++
                println("房间 ${host.getObjectId("_id").value} 清理Kotlin运行库附加和停用记录")
            }
        }
    }
    if (backup != null) {
        targets.forEach { ModpackVersionService.prepareServerMod(it) }
        KotlinModBackup.write(backup, DB.name, changes)
        changes.forEach { it.applyTo(DB, restore = false) }
    }
    println("Kotlin运行库 ${if (backup == null) "预览" else "迁移完成"}，整合包版本${versions}个，房间${rooms}个")
}
