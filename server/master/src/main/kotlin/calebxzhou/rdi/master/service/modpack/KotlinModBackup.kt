package calebxzhou.rdi.master.service.modpack

import com.mongodb.client.model.Filters.and
import com.mongodb.client.model.Filters.eq
import com.mongodb.client.model.Filters.exists
import com.mongodb.client.model.Updates.combine
import com.mongodb.client.model.Updates.set
import com.mongodb.client.model.Updates.unset
import com.mongodb.kotlin.client.coroutine.MongoDatabase
import kotlinx.coroutines.flow.firstOrNull
import org.bson.BsonDocument
import org.bson.BsonInt32
import org.bson.BsonString
import org.bson.json.JsonMode
import org.bson.json.JsonWriterSettings
import java.nio.channels.Channels
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.nio.file.StandardOpenOption.WRITE
import java.security.MessageDigest
import java.util.HexFormat

/** Only fields owned by the migration and their identity guards are kept in the backup. */
internal data class KotlinModChange(val collection: String, val before: BsonDocument, val after: BsonDocument) {
    private val fields = when (collection) {
        "modpack" -> listOf("versions")
        "host" -> listOf("extraMods", "disabledMods")
        else -> error("备份包含未知集合${collection}")
    }
    private val guards = if (collection == "modpack") listOf("_id", "mcVer", "modloader") else listOf("_id", "modpackId")
    val id = before.getObjectId("_id")

    init {
        require(guards.all { before.containsKey(it) && before[it] == after[it] }) { "备份记录身份不匹配" }
        for (doc in listOf(before, after)) {
            require(doc.keys.all { it in guards || it in fields }) { "备份包含无关字段" }
            require(fields.all { !doc.containsKey(it) || doc.isArray(it) }) { "备份中的Mod列表无效" }
            if (collection == "modpack") require(doc.isArray("versions"))
        }
        require(before != after) { "备份中存在空变更" }
    }

    private fun matches(snapshot: BsonDocument) = and((guards + fields).map { key ->
        if (snapshot.containsKey(key)) eq(key, snapshot[key]) else exists(key, false)
    })

    fun needsRestore(current: BsonDocument): Boolean {
        val tracked = BsonDocument()
        for (key in guards + fields) current[key]?.let { tracked[key] = it }
        if (tracked == before) return false
        check(tracked == after) { "${collection}/${id.value}已被修改，停止恢复" }
        return true
    }

    suspend fun applyTo(db: MongoDatabase, restore: Boolean) {
        val from = if (restore) after else before
        val to = if (restore) before else after
        val updates = fields.filter { from[it] != to[it] }.map { key ->
            if (to.containsKey(key)) set(key, to[key]) else unset(key)
        }
        val result = db.getCollection<BsonDocument>(collection).updateOne(matches(from), combine(updates))
        check(result.matchedCount == 1L) { "${collection}/${id.value}已变化，请重新预览" }
    }
}

internal object KotlinModBackup {
    private val json = JsonWriterSettings.builder().outputMode(JsonMode.EXTENDED).build()

    fun write(path: Path, database: String, changes: List<KotlinModChange>) {
        val digest = MessageDigest.getInstance("SHA-256")
        FileChannel.open(path, CREATE_NEW, WRITE).use { channel ->
            val out = Channels.newWriter(channel, Charsets.UTF_8).buffered()
            fun line(doc: BsonDocument) {
                val text = doc.toJson(json) + "\n"
                digest.update(text.toByteArray())
                out.write(text)
            }
            line(BsonDocument("kotlinMods", BsonInt32(1)).append("database", BsonString(database)))
            changes.forEach {
                line(BsonDocument("collection", BsonString(it.collection)).append("before", it.before).append("after", it.after))
            }
            out.write(BsonDocument("sha256", BsonString(HexFormat.of().formatHex(digest.digest()))).toJson() + "\n")
            out.flush()
            channel.force(true)
        }
        check(read(path, database) == changes) { "备份回读不一致，已取消迁移" }
    }

    fun read(path: Path, database: String): List<KotlinModChange> {
        val digest = MessageDigest.getInstance("SHA-256")
        val changes = mutableListOf<KotlinModChange>()
        Files.newBufferedReader(path).use { input ->
            fun next(): String = checkNotNull(input.readLine()) { "备份不完整" }
            val first = next()
            val header = BsonDocument.parse(first)
            require(header.getInt32("kotlinMods").value == 1 && header.getString("database").value == database) {
                "备份格式或数据库名称不匹配"
            }
            digest.update((first + "\n").toByteArray())
            while (true) {
                val line = next()
                val row = BsonDocument.parse(line)
                if (row.containsKey("sha256")) {
                    check(input.readLine() == null && row.getString("sha256").value == HexFormat.of().formatHex(digest.digest())) {
                        "备份校验失败"
                    }
                    break
                }
                digest.update((line + "\n").toByteArray())
                changes += KotlinModChange(row.getString("collection").value, row.getDocument("before"), row.getDocument("after"))
            }
        }
        require(changes.distinctBy { it.collection to it.id }.size == changes.size) { "备份包含重复记录" }
        return changes
    }
}

internal suspend fun restoreKotlinMods(db: MongoDatabase, path: Path, apply: Boolean) {
    val changes = KotlinModBackup.read(path, db.name)
    // Preflight every record before the first write. A prior interrupted apply/restore is safe to retry.
    val pending = changes.filter { change ->
        val current = db.getCollection<BsonDocument>(change.collection).find(eq("_id", change.id)).firstOrNull()
        checkNotNull(current) { "${change.collection}/${change.id.value}不存在，停止恢复" }
        change.needsRestore(current)
    }
    if (apply) pending.forEach { it.applyTo(db, restore = true) }
    println("Kotlin运行库 ${if (apply) "恢复完成" else "恢复预览"}，需恢复${pending.size}条，原状${changes.size - pending.size}条")
}
