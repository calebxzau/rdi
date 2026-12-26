package calebxzau.rdi.mc.client.dm

import com.google.gson.JsonParser
import org.slf4j.LoggerFactory
import java.util.Base64
import java.util.UUID

data class DmPackContext(
    val modpackId: UUID,
    val modpackName: String,
    val packVer: String,
    val modpackVersionId: UUID? = null,
    val modpackRevId: Int? = null,
) {
    val source: String get() = if (modpackVersionId == null) "v1" else "v2"

    internal fun validateHost(host: DmHostInfo) {
        require(host.modpackId == modpackId && host.modpackSource == source &&
            host.modpackVersionId == modpackVersionId && host.modpackRevId == modpackRevId &&
            (source == "v2" || host.packVer == packVer)
        ) { "房间整合包或修订不一致，请通过启动器重新加入" }
        host.version()
    }

    companion object {
        private val logger = LoggerFactory.getLogger(DmPackContext::class.java)

        fun fromSystemProperty(): Result<DmPackContext> {
            val encoded = System.getProperty("rdi.dm.pack") ?: return Result.failure(
                IllegalStateException("请从启动器打开整合包单机模式后再创建房间")
            )
            return parse(encoded).onFailure { error ->
                logger.warn("Invalid DM pack context", error)
            }.recoverCatching { error ->
                throw IllegalArgumentException("整合包启动信息无效，请从启动器重新打开整合包", error)
            }
        }

        internal fun parse(encoded: String): Result<DmPackContext> = runCatching {
            val data = JsonParser.parseString(Base64.getDecoder().decode(encoded).toString(Charsets.UTF_8)).asJsonObject
            val id = data.get("modpackId").asString
            val uuid = UUID.fromString(id)
            require(uuid.toString().equals(id, ignoreCase = true))
            val source = data.get("modpackSource")?.asString ?: "v1"
            val versionId = data.get("modpackVersionId")?.asString?.let { text ->
                UUID.fromString(text).also { require(it.toString().equals(text, ignoreCase = true)) }
            }
            val revId = data.get("modpackRevId")?.asString?.toInt()
            when (source) {
                "v1" -> require(versionId == null && revId == null && uuid.leastSignificantBits and 0xffffffffL == 0L)
                "v2" -> require(uuid.version() == 7 && versionId?.version() == 7 && revId != null && revId > 0)
                else -> throw IllegalArgumentException("未知的整合包来源")
            }
            val version = data.get("packVer").asString.trim()
            require(version.isNotEmpty())
            DmPackContext(uuid, data.get("modpackName").asString, version, versionId, revId)
        }

        fun defaultHostName(playerName: String, packName: String): String {
            val prefix = packName.trim().codePoints().limit(4).toArray()
            val suffix = if (prefix.isEmpty()) "世界" else String(prefix, 0, prefix.size)
            return "${playerName}的${suffix}"
        }
    }
}
