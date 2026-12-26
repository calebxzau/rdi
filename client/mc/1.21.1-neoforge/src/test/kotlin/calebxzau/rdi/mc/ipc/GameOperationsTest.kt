package calebxzau.rdi.mc.ipc

import calebxzau.rdi.mc.ipc.IpcClient.Reply
import calebxzhou.rdi.mc.client.mcp.McpGameInterface
import calebxzhou.rdi.mc.client.mcpimpl211.McpGameImpl
import calebxzhou.rdi.mc.common2.mcp.McpError
import calebxzhou.rdi.mc.common2.mcp.model.*
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue

class GameOperationsTest {
    private val game = object : McpGameInterface by McpGameImpl {
        override val operations = McpGameInterface.supportedOperations(jei = true, quests = true)

        override fun screenRead() = Result.success(ScreenSnapshot(1, null, "", 960, 540, 2.0, emptyList()))

        override fun screenshotPngData() = Result.success(byteArrayOf(1, 2, 3))

        override fun send(packet: McpC2SNetPacket): Result<String> {
            assertEquals(BlockHarvestResultQ::class.java.name, packet.className)
            assertEquals("1 2 3", Json.decodeFromString<BlockHarvestResultQ>(packet.reqJson).pos.toString())
            return Result.success("one\ntwo")
        }
    }
    private val api = GameOperations(game)

    @Test
    fun negotiatedOperationsRespectLoaderAndScreenshot() {
        val both = setOf("game.v1", "screenshot.v1")
        assertEquals(29, api.available(both).size)
        val forge = McpGameInterface.supportedOperations(jei = true, quests = false)
        assertEquals(27, forge.size)
        assertFalse(forge.any { it.startsWith("quest.") })
        assertFalse("recipe.query" in McpGameInterface.supportedOperations(jei = false, quests = false))
        assertFalse("screenshot.capture" in api.available(setOf("game.v1")))
        assertTrue(api.available(setOf("mcp.v1")).isEmpty())
        val fabric = GameOperations(object : McpGameInterface by game {
            override val operations = McpGameInterface.localOperations
        })
        assertEquals(11, fabric.available(both).size)
        assertFalse("block.find" in fabric.available(both))
    }

    @Test
    fun repliesPreserveSnapshotFieldsHostTextAndPng() {
        val screen = assertIs<Reply.Success>(request("screen.get", "{}"))
        val fields = Json.parseToJsonElement(screen.body.decodeToString()).jsonObject
        assertEquals("null", fields["screen"].toString())
        assertEquals("[]", fields["widgets"].toString())
        val host = assertIs<Reply.Success>(request("block.harvest_result", """{"pos":"1 2 3","invSlot":0}"""))
        assertEquals("one\ntwo", Json.decodeFromString<String>(host.body.decodeToString()))
        val image = assertIs<Reply.Success>(request("screenshot.capture", "{}"))
        assertEquals(IpcMeta.Codec.JSON_BIN, image.codec)
        val data = IpcMeta.splitJsonBin(image.body)
        assertEquals("""{"mimeType":"image/png"}""", data.json)
        assertContentEquals(byteArrayOf(1, 2, 3), ByteArray(data.binary.remaining()).also { data.binary.get(it) })
    }

    @Test
    fun hostOperationsDecodeSharedArgumentsAndSendTypedPackets() {
        val vectors = checkNotNull(javaClass.getResourceAsStream("/arguments.json")).bufferedReader().use {
            Json.parseToJsonElement(it.readText()).jsonObject
        }
        val hostTypes = mapOf(
            "block.harvest_result" to BlockHarvestResultQ::class.java,
            "block.place_box" to BlockPlaceBoxQ::class.java,
            "block.place_discrete" to BlockPlaceDiscreteQ::class.java,
            "block.break_box" to BlockBreakBoxQ::class.java,
            "block.break_discrete" to BlockBreakDiscreteQ::class.java,
            "block.use_item" to BlockUseItemQ::class.java,
            "container.list" to ContainerSlotListQ::class.java,
            "container.move" to ContainerMoveQ::class.java,
            "container.drop" to ContainerDropItemQ::class.java,
            "craft.execute" to CraftQ::class.java,
        )
        for ((method, type) in hostTypes) {
            val tool = when (method) {
                "container.list" -> "container_slot_list"
                "container.move" -> "container_slot_move"
                "container.drop" -> "container_drop_item"
                "craft.execute" -> "craft"
                else -> method.replace('.', '_')
            }
            val args = vectors.getValue(tool).jsonObject
            val dispatcher = GameOperations(object : McpGameInterface by game {
                override fun send(packet: McpC2SNetPacket): Result<String> {
                    assertEquals(type.name, packet.className)
                    val forwarded = Json.parseToJsonElement(packet.reqJson).jsonObject
                    // The host serializer omits default values. Compare the decoded values instead.
                    val serializer = kotlinx.serialization.serializer(type)
                    assertEquals(
                        Json.decodeFromJsonElement(serializer, args),
                        Json.decodeFromJsonElement(serializer, forwarded),
                    )
                    return Result.success("ok")
                }
            })
            val reply = dispatcher.request(method, args.toString().encodeToByteArray()).get(5, TimeUnit.SECONDS)
            assertIs<Reply.Success>(reply, method)
        }
    }

    @Test
    fun errorsRejectLegacyMethodsAndInvalidArguments() {
        assertEquals("METHOD_NOT_FOUND", assertIs<Reply.Error>(request("mcp.call", "{}")).code)
        assertEquals("INVALID_PARAMS", assertIs<Reply.Error>(request("screen.get", """{"tool":"player"}""")).code)
        assertEquals("INVALID_PARAMS", assertIs<Reply.Error>(request("screen.click", """{"version":1,"widget":0,"button":3}""")).code)
        assertEquals("INVALID_PARAMS", assertIs<Reply.Error>(request("block.harvest_result", """{"className":"fake"}""")).code)
    }

    @Test
    fun screenClickTimeoutIsReportedSeparatelyFromGameErrors() {
        val delayed = GameOperations(object : McpGameInterface by game {
            override fun screenClick(req: ScreenClickQ): Result<ScreenSnapshot> =
                Result.failure(McpError("game thread timed out", TimeoutException()))
        })
        val reply = delayed.request("screen.click", """{"version":1,"widget":0}""".encodeToByteArray())
            .get(5, TimeUnit.SECONDS)
        assertEquals("TIMEOUT", assertIs<Reply.Error>(reply).code)
    }

    @Test
    fun cancellingAnOperationInterruptsItsWait() {
        val started = CountDownLatch(1)
        val interrupted = CountDownLatch(1)
        val waiting = GameOperations(object : McpGameInterface by game {
            override fun send(packet: McpC2SNetPacket) = runCatching {
                started.countDown()
                try {
                    Thread.sleep(30_000)
                } catch (error: InterruptedException) {
                    interrupted.countDown()
                    throw error
                }
                "done"
            }
        })
        val result = waiting.request("block.harvest_result", """{"pos":"1 2 3","invSlot":0}""".encodeToByteArray())
        assertTrue(started.await(5, TimeUnit.SECONDS))
        result.cancel(true)
        assertTrue(interrupted.await(5, TimeUnit.SECONDS))
    }

    private fun request(method: String, body: String) =
        api.request(method, body.encodeToByteArray()).get(5, TimeUnit.SECONDS)
}
