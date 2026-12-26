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
import java.util.concurrent.ExecutionException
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

    @Test
    fun ticketAndGatewayForTheTrialMustStayOnNumericLoopback() {
        for (origin in listOf("http://127.0.0.1:1234", "http://[::1]:1234")) {
            DmPrefetchMode.requireLocal(URI(origin))
        }
        for (origin in listOf("http://localhost:1234", "http://127.0.0.1:0", "http://user@127.0.0.1",
            "http://127.0.0.1:1234/?q=1", "https://127.0.0.1:1234", "http://192.168.1.1:1234")) {
            assertFailsWith<IllegalArgumentException> { DmPrefetchMode.requireLocal(URI(origin)) }
        }
    }

    @Test
    fun guestAttachFailureOrInvalidCapabilitiesCannotStartPrefetch() {
        for (capabilities in listOf(null, """["join"]""", """["join","prefetch","takeover"]""",
            """["join","prefetch","prefetch"]""")) {
            val link = Link()
            val bridge = link.bridge
            bridge.connection(DmBridge.Connection.Connected)
            val session = bridge.enter(identity.copy(capabilities = DmBridge.VISITOR_CAPABILITIES), id)
            val attach = link.take("dm.attach")
            if (capabilities == null) {
                attach.reply.completeExceptionally(IOException("attach failed"))
            } else {
                attach.complete(JsonObject(vector("attached") + ("capabilities" to Json.parseToJsonElement(capabilities))))
            }
            val worker = DmGuestPrefetch(bridge, session, operationId, { error("unexpected confirmation") })
            if (capabilities == """["join"]""") {
                assertFailsWith<IllegalStateException> { worker.run() }
            } else {
                assertFailsWith<ExecutionException> { worker.run() }
            }
            assertTrue(link.calls.isEmpty())
            bridge.leave(session)
            link.take("dm.detach", vector("detach")).complete(vector("detached"))
        }
    }

    @Test
    fun interruptedGuestCannotRefreshOrReportSuccessAfterRejoining() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val trial = identity.copy(capabilities = DmBridge.VISITOR_CAPABILITIES)
        val first = bridge.enter(trial, id)
        val firstAttach = link.take("dm.attach")
        firstAttach.complete(JsonObject(vector("attached") + ("capabilities" to firstAttach.body.getValue("capabilities"))))
        val oldReply = bridge.prefetch(first, operationId, id)
        val stale = link.take("dm.prefetch")
        bridge.leave(first)
        val next = bridge.enter(trial)
        assertNotEquals(first.id, next.id)
        assertTrue(first.ended.isCancelled)
        val detach = link.take("dm.detach", vector("detach"))
        assertTrue(link.calls.isEmpty())
        detach.complete(vector("detached"))
        val nextAttach = link.take("dm.attach")
        nextAttach.complete(JsonObject(vector("attached") + mapOf(
            "dmSessionId" to JsonPrimitive(next.id.toString()),
            "capabilities" to nextAttach.body.getValue("capabilities"),
        )))
        stale.complete(JsonObject(stale.body + ("state" to JsonPrimitive("completed"))))
        assertFailsWith<CompletionException> { oldReply.join() }
        bridge.leave(first)
        assertEquals(next.id, bridge.binding(next)?.id)
        bridge.connection(DmBridge.Connection.Disconnected)
        assertTrue(next.ended.isCompletedExceptionally)
        assertFailsWith<CompletionException> { bridge.prefetch(next, operationId, id).join() }
        assertTrue(link.calls.isEmpty())
    }

    @Test
    fun failedGuestOperationStopsWithoutRetryingOrConfirming() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val trial = identity.copy(capabilities = DmBridge.VISITOR_CAPABILITIES)
        val session = bridge.enter(trial, id)
        val attach = link.take("dm.attach")
        attach.complete(JsonObject(vector("attached") + ("capabilities" to attach.body.getValue("capabilities"))))
        link.onCall = { call ->
            link.take("dm.prefetch")
            call.complete(JsonObject(call.body + mapOf(
                "state" to JsonPrimitive("failed"), "error" to JsonPrimitive("MembershipRevoked"),
            )))
        }
        val worker = DmGuestPrefetch(bridge, session, operationId, { error("unexpected confirmation") })
        assertEquals("MembershipRevoked", assertFailsWith<IOException> { worker.run() }.message)
        assertTrue(link.calls.isEmpty())
    }

    @Test
    fun writerNegotiationRejectsFallbackAndMissingCapabilities() {
        for (invalid in listOf(
            vector("attached"),
            JsonObject(writerReply() + ("capabilities" to Json.parseToJsonElement("""["join","host","takeover"]"""))),
        )) {
            val link = Link()
            val bridge = link.bridge
            bridge.connection(DmBridge.Connection.Connected)
            val session = bridge.enter(identity.copy(capabilities = DmBridge.WRITER_CAPABILITIES), id)
            link.take("dm.attach").complete(invalid)
            assertNull(bridge.binding(session))
            assertFailsWith<IOException> {
                bridge.runOperation(session, "dm.capture.begin", identity.hostId, JsonObject(emptyMap()), 500)
            }
            assertTrue(link.calls.isEmpty())
        }
    }

    @Test
    fun tunnelRequiresExplicitAgreementOnBothSides() {
        val withTunnel = JsonObject(writerReply() + ("capabilities" to Json.parseToJsonElement(
            """["join","host","takeover","prefetch","launcherWriter","launcherTunnel"]"""
        )))
        for (offered in listOf(false, true)) for (accepted in listOf(false, true)) {
            val link = Link()
            val bridge = link.bridge
            bridge.connection(DmBridge.Connection.Connected)
            val caps = if (offered) DmBridge.TUNNEL_CAPABILITIES else DmBridge.WRITER_CAPABILITIES
            val session = bridge.enter(identity.copy(capabilities = caps), id)
            link.take("dm.attach").complete(if (accepted) withTunnel else writerReply())
            assertEquals(offered == accepted, bridge.binding(session) != null)
        }
    }

    @Test
    fun writerSendsOneRequestAndPollsItsOwnOperationId() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val session = bridge.enter(identity.copy(hostId = null, capabilities = DmBridge.WRITER_CAPABILITIES), id)
        link.take("dm.attach").complete(writerReply())
        assertEquals("launcher", bridge.binding(session)?.writer)
        val result = JsonObject(mapOf("sequence" to JsonPrimitive(1)))
        val methods = mutableListOf<String>()
        var operation: UUID? = null
        link.onCall = { call ->
            methods += call.method
            val key = call.body.id("operationId")
            assertEquals(7, key.version())
            if (call.method == "dm.capture.begin") {
                operation = key
                assertEquals(JsonNull, call.body["hostId"])
                call.complete(JsonObject(call.body + ("state" to JsonPrimitive("running"))))
            } else {
                assertEquals(operation, key)
                assertEquals(setOf("operationId", "dmSessionId"), call.body.keys)
                call.complete(JsonObject(call.body + mapOf(
                    "state" to JsonPrimitive("completed"), "result" to result,
                )))
            }
        }
        assertEquals(result, bridge.runOperation(session, "dm.capture.begin", null, JsonObject(emptyMap()), 5000))
        assertEquals(listOf("dm.capture.begin", "dm.operation"), methods)
    }

    @Test
    fun interruptedWriterWaitsForCancellationToReleaseItsOperation() {
        val link = Link()
        val bridge = link.bridge
        bridge.connection(DmBridge.Connection.Connected)
        val session = bridge.enter(identity.copy(capabilities = DmBridge.WRITER_CAPABILITIES), id)
        link.take("dm.attach").complete(writerReply())
        val methods = mutableListOf<String>()
        link.onCall = { call ->
            methods += call.method
            val state = when (call.method) {
                "dm.capture.batch" -> {
                    Thread.currentThread().interrupt()
                    "running"
                }
                "dm.cancel" -> "cancelling"
                else -> "cancelled"
            }
            call.complete(JsonObject(call.body + ("state" to JsonPrimitive(state))))
        }
        try {
            assertFailsWith<InterruptedException> {
                bridge.runOperation(session, "dm.capture.batch", identity.hostId, JsonObject(emptyMap()), 5000)
            }
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
        assertEquals(listOf("dm.capture.batch", "dm.cancel", "dm.operation"), methods)
        assertEquals(1, link.calls.map { it.body.id("operationId") }.toSet().size)
    }

    @Test
    fun serverShutdownDoesNotWaitPastItsDeadlineForCancellation() {
        for (method in listOf("dm.leaving", "dm.saveFailed")) {
            val link = Link()
            val bridge = link.bridge
            bridge.connection(DmBridge.Connection.Connected)
            val session = bridge.enter(identity.copy(capabilities = DmBridge.WRITER_CAPABILITIES), id)
            link.take("dm.attach").complete(writerReply())
            val start = System.nanoTime()
            val error = assertFailsWith<IOException> {
                bridge.runOperation(session, method, identity.hostId, JsonObject(emptyMap()), 30)
            }
            assertTrue(System.nanoTime() - start < 2_000_000_000L)
            assertTrue(error.cause is java.util.concurrent.TimeoutException)
            val request = link.take(method)
            val cancel = link.take("dm.cancel")
            assertEquals(request.body.id("operationId"), cancel.body.id("operationId"))
            assertTrue(link.calls.isEmpty())
        }
    }

    private fun writerReply() = JsonObject(vector("attached") + mapOf(
        "writer" to JsonPrimitive("launcher"),
        "capabilities" to Json.parseToJsonElement("""["join","host","takeover","prefetch","launcherWriter"]"""),
    ))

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
