package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Version
import com.google.gson.JsonObject
import java.util.UUID

class DmHttpStatusException(val status: Int) : IllegalArgumentException("DM服务器返回HTTP$status")

data class DmHostInfo(
    val id: UUID,
    val name: String,
    val state: String? = null,
    val gamePort: Int? = null,
    val checkpointCycleId: UUID? = null,
    /** "Electing" or "Claimed" while a takeover is in progress. */
    val takeover: String? = null,
    /** Overall hash of the room's static registries; null until the room records its mods. */
    val modFingerprint: String? = null,
    val creatorId: UUID? = null,
    val lastHostId: UUID? = null,
    val modpackId: UUID? = null,
    val packVer: String? = null,
    val checkpointSequence: Long = 0,
    val checkpointManifestSha1: String? = null,
    val modpackSource: String = "v1",
    val modpackVersionId: UUID? = null,
    val modpackRevId: Int? = null,
)
data class DmCandidateMetrics(
    val startupMs: Long?,
    val maxMemoryBytes: Long,
    val cpuCores: Int,
    val rttMs: Int?,
    val downloadBps: Long?,
    val uploadBps: Long?,
    val registryFingerprint: String? = null,
)
sealed interface DmTakeoverClaim {
    data class Granted(val claimId: UUID, val leaseMs: Long) : DmTakeoverClaim
    data class Pending(val retryAfterMs: Long) : DmTakeoverClaim
    data class Claimed(val retryAfterMs: Long) : DmTakeoverClaim
    data object HostOnline : DmTakeoverClaim
    /** This player's mods differ from the room's. */
    data object Incompatible : DmTakeoverClaim
}
data class DmGatewayInfo(
    val publicHost: String?,
    val tunnelPort: Int,
    val worldCheckpointApiVersion: Int? = null,
    val serverTimeSeconds: Long? = null,
)
data class DmWorldSnapshotLimits(
    val maxUploadBytes: Long,
    val maxExpandedBytes: Long,
    val maxFileBytes: Long,
    val maxNbtBytes: Long,
    val maxMetadataBytes: Long,
    val maxWorldEntries: Int,
    val maxPathBytes: Int,
    val maxPathDepth: Int,
)

internal fun validateWorldSnapshotLimits(limits: DmWorldSnapshotLimits) {
    require(limits.maxUploadBytes > 0L)
    require(limits.maxExpandedBytes > 0L)
    require(limits.maxFileBytes > 0L)
    require(limits.maxNbtBytes > 0L)
    require(limits.maxMetadataBytes > 0L)
    require(limits.maxWorldEntries > 0)
    require(limits.maxPathBytes > 0)
    require(limits.maxPathDepth > 0)
}

internal fun JsonObject.asVersion() = Version(
    get("sequence").asString.toUInt(), UUID.fromString(get("cycleId").asString),
    java.util.HexFormat.of().parseHex(get("manifestSha1").asString),
)

internal fun Version.json() = JsonObject().apply {
    addProperty("sequence", sequence.toLong())
    addProperty("cycleId", cycle.toString())
    addProperty("manifestSha1", java.util.HexFormat.of().formatHex(digest))
}

internal fun DmHostInfo.version() = Version(
    checkpointSequence.also { require(it in 1..UInt.MAX_VALUE.toLong()) }.toUInt(),
    requireNotNull(checkpointCycleId), java.util.HexFormat.of().parseHex(requireNotNull(checkpointManifestSha1)),
)
