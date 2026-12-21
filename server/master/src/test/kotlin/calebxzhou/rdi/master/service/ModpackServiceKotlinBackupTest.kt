package calebxzhou.rdi.master.service

import calebxzhou.rdi.master.service.modpack.KotlinModBackup
import calebxzhou.rdi.master.service.modpack.KotlinModChange
import calebxzhou.rdi.master.service.modpack.migrateKotlinProvider
import org.bson.BsonArray
import org.bson.BsonDocument
import org.bson.BsonInt64
import org.bson.BsonObjectId
import org.bson.BsonString
import org.junit.jupiter.api.io.TempDir
import java.nio.file.FileAlreadyExistsException
import java.nio.file.Files
import java.nio.file.Path
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class ModpackServiceKotlinBackupTest {
    private val before = BsonDocument("_id", BsonObjectId()).append("modpackId", BsonObjectId())
        .append("extraMods", BsonArray(listOf(BsonDocument("fileId", BsonString("old")))))
    private val after = before.clone().append("extraMods", BsonArray())
    private val change = KotlinModChange("host", before, after)

    @Test
    fun migrationPreservesVersionTimeAndMetadata() {
        val version = BsonDocument("name", BsonString("1.0"))
            .append("time", BsonInt64(1699999999123L))
            .append("changelog", BsonString("原始更新说明"))
        val provider = BsonDocument("slug", BsonString("kotlin-for-forge"))
        val expected = version.clone().append("mods", BsonArray(listOf(provider)))
        version.migrateKotlinProvider(provider)
        assertEquals(expected, version)
    }

    @Test
    fun roundTripGuardsIdentityAndLegacyBson(@TempDir dir: Path) {
        val path = dir.resolve("before.jsonl")
        val version = BsonDocument("time", BsonInt64(12))
        val pack = BsonDocument("_id", BsonObjectId()).append("mcVer", BsonString("V201"))
            .append("modloader", BsonString("forge")).append("versions", BsonArray(listOf(version)))
        val next = pack.clone()
        next.getArray("versions")[0].asDocument()["time"] = BsonInt64(99)
        val changes = listOf(change, KotlinModChange("modpack", pack, next))
        KotlinModBackup.write(path, "test", changes)
        assertEquals(changes, KotlinModBackup.read(path, "test"))
        assertFailsWith<IllegalArgumentException> { KotlinModBackup.read(path, "another") }
        assertFailsWith<FileAlreadyExistsException> { KotlinModBackup.write(path, "test", changes) }
        assertFalse(change.needsRestore(before))
        assertTrue(change.needsRestore(after.clone().append("name", BsonString("renamed"))))
        assertFailsWith<IllegalStateException> { change.needsRestore(after.clone().append("disabledMods", BsonArray())) }
        assertFailsWith<IllegalStateException> { change.needsRestore(after.clone().append("modpackId", BsonObjectId())) }
    }

    @Test
    fun refusesTruncationOrEditedRecords(@TempDir dir: Path) {
        val path = dir.resolve("backup.jsonl")
        KotlinModBackup.write(path, "test", listOf(change))
        val lines = Files.readAllLines(path)
        Files.write(path, lines.dropLast(1))
        assertFailsWith<IllegalStateException> { KotlinModBackup.read(path, "test") }
        Files.write(path, lines.map { it.replace("old", "modified") })
        assertFailsWith<IllegalStateException> { KotlinModBackup.read(path, "test") }
    }

    @Test
    fun refusesUnexpectedFieldsOrCollections() {
        assertFailsWith<IllegalArgumentException> { KotlinModChange("host", before, after.clone().append("name", BsonString("x"))) }
        assertFailsWith<IllegalStateException> { KotlinModChange("player", before, after) }
        assertFailsWith<IllegalArgumentException> { KotlinModChange("host", before, after.clone().append("_id", BsonObjectId())) }
    }
}
