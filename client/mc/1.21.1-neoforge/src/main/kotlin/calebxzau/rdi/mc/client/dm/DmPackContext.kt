package calebxzau.rdi.mc.client.dm

import com.google.gson.JsonParser
import org.slf4j.LoggerFactory
import java.util.Base64
import java.util.UUID

data class DmPackContext(val modpackId: UUID, val modpackName: String, val packVer: String) {
    internal fun validateHost(host: DmHostInfo) {
        require(host.modpackId == modpackId && host.packVer == packVer) { "房间整合包或版本不一致" }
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
            require(uuid.toString().equals(id, ignoreCase = true) && uuid.leastSignificantBits and 0xffffffffL == 0L)
            val version = data.get("packVer").asString.trim()
            require(version.isNotEmpty())
            DmPackContext(uuid, data.get("modpackName").asString, version)
        }

        fun defaultHostName(playerName: String, packName: String): String {
            val prefix = packName.trim().codePoints().limit(4).toArray()
            val suffix = if (prefix.isEmpty()) "世界" else String(prefix, 0, prefix.size)
            return "${playerName}的${suffix}"
        }
    }
}
