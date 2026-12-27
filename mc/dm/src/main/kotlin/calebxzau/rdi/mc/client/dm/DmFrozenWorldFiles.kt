package calebxzau.rdi.mc.client.dm

import java.io.ByteArrayOutputStream
import java.util.UUID
import java.util.zip.GZIPOutputStream

/** Captured on the server thread. Only detached payloads reach the staging worker. */
internal class DmFrozenWorldFiles {
    private class Payload(val bytes: ByteArray, val gzip: Boolean)

    private val files = linkedMapOf<String, Payload>()
    val paths: Set<String> get() = files.keys

    fun putNbt(path: String, raw: ByteArray) {
        files[path] = Payload(raw, gzip = true)
    }

    fun putPlayerJson(id: UUID, stats: String, advancements: String) {
        files["stats/$id.json"] = Payload(stats.encodeToByteArray(), gzip = false)
        files["advancements/$id.json"] = Payload(advancements.encodeToByteArray(), gzip = false)
    }

    /** Match the vanilla file formats. Compression runs after the tick. */
    fun forStaging(): Map<String, ByteArray> = files.mapValues { (_, payload) ->
        if (payload.gzip) {
            ByteArrayOutputStream().also { out ->
                GZIPOutputStream(out).use { it.write(payload.bytes) }
            }.toByteArray()
        } else payload.bytes
    }
}
