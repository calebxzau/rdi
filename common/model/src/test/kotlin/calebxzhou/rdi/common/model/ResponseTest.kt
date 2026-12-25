package calebxzhou.rdi.common.model

import calebxzhou.rdi.common.serdesJson
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class ResponseTest {
    @Test
    fun `response round trips error code and current revision`() {
        val response = Response<String>(
            code = -1,
            msg = "revision conflict",
            errorCode = "revision_conflict",
            currentRevision = 12,
        )

        val encoded = serdesJson.encodeToString(response)
        assertTrue(encoded.contains("\"errorCode\":\"revision_conflict\""))
        assertTrue(encoded.contains("\"currentRevision\":12"))
        assertEquals(response, serdesJson.decodeFromString<Response<String>>(encoded))
    }
}
