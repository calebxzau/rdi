package calebxzhou.rdi.common.model

import kotlinx.serialization.Serializable

@Serializable
data class Response<T>(
    val code: Int,
    val msg: String,
    val data: T? = null,
    /** Stable machine-readable error identifier; null preserves old payloads. */
    val errorCode: String? = null,
    /** Current revision returned when an optimistic-concurrency check fails. */
    val currentRevision: Long? = null,
) {
    val ok = code == 0
}
