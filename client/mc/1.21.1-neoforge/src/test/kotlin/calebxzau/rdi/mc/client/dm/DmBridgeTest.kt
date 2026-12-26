package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.dm.DmBridge
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.io.IOException
import java.net.URI
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CompletionException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DmBridgeTest {
    private val vectors = Json.parseToJsonElement(
        checkNotNull(javaClass.getResource("/session.json")).readText(),
    ).jsonObject
    private val attach = vector("attach")
    private val id = attach.id("dmSessionId")
    private val operationId = vector("operation").id("operationId")
    private val identity = DmBridge.Identity(
        attach.id("accountId"),
        attach.getValue("origin").jsonPrimitive.content,
        attach.id("hostId"),
        attach.getValue("layout").jsonPrimitive.content,
        linkedSetOf("join", "host", "takeover"),
    )

    @Test
    fun sendsSharedVectorsAndUsesNegotiatedCapabilities() {
        val link = Link()
        val bridge = link.bridge
        val session = bridge.enter(identity, id)
        assertTrue(link.calls.isEmpty())

        bridge.connection(DmBridge.Connection.Connected)
        assertNull(bridge.binding(session))
        link.take("dm.attach", attach).complete(vector("attached"))
        assertEquals(DmBridge.Binding(id, identity.capabilities), bridge.binding(session))

        val poll = bridge.operation(session, operationId)
        link.take("dm.operation", vector("operation")).complete(vector("cancelled"))
        assertEquals(vector("cancelled"), poll.join())

        val cancel = bridge.cancel(session, operationId)
        link.take("dm.cancel", vector("operation")).complete(vector("cancelled"))
        assertEquals(vector("cancelled"), cancel.join())

        bridge.leave(session)
        assertNull(bridge.binding(session))
        link.take("dm.detach", vector("detach")).complete(vector("detached"))
        assertTrue(link.calls.isEmpty())

        val create = bridge.enter(identity.copy(hostId = null))
        assertEquals(7, create.id.version())
        assertNotEquals(id, create.id)
        val creation = link.take("dm.attach")
        assertEquals(JsonNull, creation.body["hostId"])
        val guestOnly = Json.parseToJsonElement("""["join"]""")
        creation.complete(JsonObject(vector("attached") + mapOf(
            "dmSessionId" to JsonPrimitive(create.id.toString()),
            "capabilities" to guestOnly,
        )))
        assertEquals(DmBridge.Binding(create.id, setOf("join")), bridge.binding(create))
    }

    @Test
    fun lateAttachAndOperationCannotReplaceCurrentScope() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val first = bridge.enter(identity, id)
        val firstAttach = link.take("dm.attach", attach)
        bridge.leave(first)
        val secondId = vector("stale").id("dmSessionId")
        val second = bridge.enter(identity, secondId)
        assertTrue(link.calls.isEmpty())

        firstAttach.complete(vector("attached"))
        assertNull(bridge.binding(first))
        assertNull(bridge.binding(second))
        val detach = link.take("dm.detach", vector("detach"))
        assertTrue(link.calls.isEmpty())
        detach.complete(vector("detached"))

        val payload = JsonObject(attach + vector("stale"))
        link.take("dm.attach", payload).complete(JsonObject(vector("attached") + vector("stale")))
        val operation = bridge.operation(second, operationId)
        val delayed = link.take("dm.operation", JsonObject(vector("operation") + vector("stale")))

        bridge.leave(first)
        assertEquals(secondId, bridge.binding(second)?.id)
        bridge.leave(second)
        link.take("dm.detach", vector("stale")).complete(JsonObject(vector("detached") + vector("stale")))
        val third = bridge.enter(identity)
        val thirdId = JsonPrimitive(third.id.toString())
        link.take("dm.attach").complete(JsonObject(vector("attached") + ("dmSessionId" to thirdId)))
        delayed.complete(JsonObject(vector("cancelled") + vector("stale")))
        assertFailsWith<CompletionException> { operation.join() }
        assertEquals(third.id, bridge.binding(third)?.id)
    }

    @Test
    fun legacyInspectWorksWithoutBindingAndMatchedScopeQualifiesIt() {
        val link = Link()
        val bridge = link.bridge
        val session = bridge.enter(identity, id)
        val body = JsonObject(mapOf("operationId" to JsonPrimitive(operationId.toString())))
        val reply = JsonObject(body + ("verified" to JsonPrimitive(true)))
        val legacy = bridge.inspect(identity, body)
        link.take("dm.inspect", body).complete(reply)
        assertEquals(reply, legacy.join())
        bridge.connection(DmBridge.Connection.Connected)
        link.take("dm.attach", attach).complete(vector("attached"))
        val scoped = bridge.inspect(identity, body)
        link.take("dm.inspect", vector("operation")).complete(reply)
        assertEquals(reply, scoped.join())
        val other = bridge.inspect(identity.copy(accountId = UUID(0, 0)), body)
        link.take("dm.inspect", body).complete(reply)
        assertEquals(reply, other.join())
        val pending = bridge.inspect(identity, body)
        val delayed = link.take("dm.inspect", vector("operation"))
        bridge.connection(DmBridge.Connection.Disconnected)
        assertNull(bridge.binding(session))
        delayed.complete(reply)
        assertFailsWith<CompletionException> { pending.join() }
    }

    @Test
    fun unknownAttachOutcomeIsRetiredBeforeEnteringAnotherHost() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val first = bridge.enter(identity, id)
        link.take("dm.attach", attach).reply.completeExceptionally(IOException("lost response"))
        assertNull(bridge.binding(first))
        assertEquals(1, link.errors.size)
        val next = bridge.enter(identity)
        assertNull(bridge.binding(next))
        link.take("dm.detach", vector("detach")).complete(vector("detached"))
        link.take("dm.attach")
    }

    @Test
    fun transientHealthLossDuringAttachKeepsConfirmedBinding() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val session = bridge.enter(identity, id)
        val pending = link.take("dm.attach", attach)
        bridge.connection(DmBridge.Connection.Unresponsive)
        pending.complete(vector("attached"))
        bridge.connection(DmBridge.Connection.Connected)
        assertEquals(id, bridge.binding(session)?.id)
        assertTrue(link.calls.isEmpty())
    }

    @Test
    fun trialRequiresExplicitLoopbackAndMatchingLaunchTarget() {
        val host = identity.hostId!!
        val config = DmConfig(URI(identity.origin))
        DmPrefetchMode.validate("rust", host, config, host)
        DmPrefetchMode.validate("rust", host, DmConfig(URI("http://[::1]:15566/")), host)
        assertFailsWith<IllegalArgumentException> { DmPrefetchMode.validate(null, host, config, host) }
        assertFailsWith<IllegalArgumentException> { DmPrefetchMode.validate("rust", null, config, host) }
        assertFailsWith<IllegalArgumentException> { DmPrefetchMode.validate("rust", id, config, host) }
        assertFailsWith<IllegalArgumentException> {
            DmPrefetchMode.validate("rust", host, config.copy(master = URI("http://127.0.0.1/")), host)
        }
        for (origin in listOf("https://127.0.0.1/", "http://localhost/", "http://192.168.1.1/")) {
            assertFailsWith<IllegalArgumentException> {
                DmPrefetchMode.validate("rust", host, DmConfig(URI(origin)), host)
            }
        }
    }

    @Test
    fun guestRequiresNegotiatedPrefetchAndPollsOneOperationUntilConfirmed() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val trial = identity.copy(capabilities = linkedSetOf("join", "prefetch"))
        val session = bridge.enter(trial, id)
        val attach = link.take("dm.attach")
        assertEquals(Json.parseToJsonElement("""["join","prefetch"]"""), attach.body["capabilities"])
        attach.complete(JsonObject(vector("attached") + ("capabilities" to attach.body.getValue("capabilities"))))
        var requestedOperation: UUID? = null
        val delays = mutableListOf<Long>()
        val confirmed = mutableListOf<UInt>()
        lateinit var worker: DmGuestPrefetch
        worker = DmGuestPrefetch(bridge, session, operationId, { confirmed.add(it.sequence) }) { seconds ->
            delays += seconds
            if (delays.size == 2) worker.cancel()
        }
        link.onCall = { call ->
            val body = call.body
            when (call.method) {
                "dm.prefetch" -> {
                    assertEquals(setOf("dmSessionId", "operationId", "hostId", "candidateId"), body.keys)
                    assertEquals(operationId, body.id("candidateId"))
                    assertEquals(identity.hostId, body.id("hostId"))
                    assertEquals(7, body.id("operationId").version())
                    requestedOperation = body.id("operationId")
                    call.complete(JsonObject(body + ("state" to JsonPrimitive("running"))))
                    link.take("dm.prefetch")
                }
                "dm.operation" -> {
                    assertEquals(requestedOperation, body.id("operationId"))
                    call.complete(JsonObject(body + mapOf(
                        "state" to JsonPrimitive("completed"),
                        "result" to Json.parseToJsonElement("""{
                            "confirmed":{"sequence":9,"cycleId":"$id","manifestSha1":"0000000000000000000000000000000000000000"},
                            "poll":900,"receivedBytes":0,"downloadBps":null
                        }"""),
                    )))
                    link.take("dm.operation")
                }
            }
        }
        worker.run()
        assertEquals(listOf(1L, 900L), delays)
        assertEquals(listOf(9u), confirmed)
        assertTrue(link.calls.isEmpty())
    }

    @Test
    fun guestCancelsInFlightOperationAndIgnoresLateResult() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val trial = identity.copy(capabilities = linkedSetOf("join", "prefetch"))
        val session = bridge.enter(trial, id)
        val attach = link.take("dm.attach")
        attach.complete(JsonObject(vector("attached") + ("capabilities" to attach.body.getValue("capabilities"))))
        val worker = DmGuestPrefetch(bridge, session, operationId, { error("unexpected confirmation") })
        link.onCall = { call ->
            if (call.method == "dm.prefetch") {
                link.take("dm.prefetch")
                worker.cancel()
                val cancelled = link.take("dm.cancel")
                assertEquals(call.body.id("operationId"), cancelled.body.id("operationId"))
                cancelled.complete(JsonObject(cancelled.body + ("state" to JsonPrimitive("cancelling"))))
                call.complete(JsonObject(call.body + ("state" to JsonPrimitive("cancelled"))))
            }
        }
        worker.run()
        assertTrue(link.calls.isEmpty())
    }

    @Test
    fun joinOnlyBindingRejectsPrefetchWithoutSendingAnyRequest() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val session = bridge.enter(identity.copy(capabilities = linkedSetOf("join", "prefetch")), id)
        val joinOnly = Json.parseToJsonElement("""["join"]""")
        link.take("dm.attach").complete(JsonObject(vector("attached") + ("capabilities" to joinOnly)))
        val result = bridge.prefetch(session, operationId, id)
        assertFailsWith<CompletionException> { result.join() }
        assertTrue(link.calls.isEmpty())
    }

    private fun vector(name: String) = vectors.getValue(name).jsonObject

    private fun JsonObject.id(key: String) = UUID.fromString(getValue(key).jsonPrimitive.content)

    private class Link {
        data class Call(val method: String, val body: JsonObject, val reply: CompletableFuture<String>) {
            fun complete(data: JsonObject) = reply.complete(data.toString())
        }

        var onCall: (Call) -> Unit = {}
        val calls = ArrayDeque<Call>()
        val errors = mutableListOf<Throwable>()
        val bridge = DmBridge({ method, json ->
            CompletableFuture<String>().also { reply ->
                val call = Call(method, Json.parseToJsonElement(json).jsonObject, reply)
                calls.add(call)
                onCall(call)
            }
        }, { _, error -> errors.add(error) })

        fun take(method: String, body: JsonObject? = null): Call = calls.removeFirst().also {
            assertEquals(method, it.method)
            if (body != null) assertEquals(body, it.body)
        }
    }
}
