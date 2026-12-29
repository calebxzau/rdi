package calebxzau.rdi.mc.client.dm.v3

import com.github.luben.zstd.ZstdCompressCtx
import com.github.luben.zstd.ZstdInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.File
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFails
import kotlin.test.assertTrue

class ProtocolTest {
    private fun id(n: Int) = UUID.fromString("01900000-0000-7000-8000-00000000000$n")
    private fun data(n: Int) = when (n) {
        0 -> byteArrayOf()
        1, 2 -> ByteArray(512) { (it * it / 13 + it * 3).toByte() }.apply { this[200] = n.toByte() }
        else -> byteArrayOf(n.toByte(), 0, -2)
    }
    private fun obj(n: Int) = ObjectRef(data(n))
    private fun source(k: Key) = data((1..5).first { obj(it) == k.obj })
    private fun stage(k: Key, raw: ByteArray) = assertContentEquals(source(k), raw)

    private val group = Group("", -2, 127, 0)
    private val extra = Group("dimensions/mod/a", 2, -1, 1)
    private val base = Manifest(id(4), 127u, id(5), Records(
        mapOf(
            extra to mapOf(3 to Chunk.Put(obj(3), 10u)),
            group to mapOf(0 to Chunk.Put(obj(1), 5u), 8 to Chunk.Put(obj(3), 6u), 1023 to Chunk.Put(obj(4), 7u))
        ),
        mapOf("data" to FileOp.Dir, "data/猫" to FileOp.Raw(obj(3)), "data/猪" to FileOp.Raw(obj(0)))
    ))
    private val target = Manifest(id(4), 128u, id(6), Records(
        base.records.groups + (group to mapOf(0 to Chunk.Put(obj(2), UInt.MAX_VALUE), 1023 to Chunk.Put(obj(4), 9u))),
        mapOf("data" to FileOp.Dir, "data/熊" to FileOp.Raw(obj(3)), "data/猪" to FileOp.Raw(obj(0)),
            "level.dat" to FileOp.Nbt(obj(5)), "empty" to FileOp.Dir)
    ))
    private val delta = Delta(id(4), base.version(), target.version(), Records(
        mapOf(group to mapOf(0 to Chunk.Put(obj(2), UInt.MAX_VALUE), 8 to Chunk.Delete, 1023 to Chunk.Meta(9u))),
        mapOf("data/猫" to FileOp.Delete, "data/熊" to FileOp.Raw(obj(3)), "level.dat" to FileOp.Nbt(obj(5)), "empty" to FileOp.Dir)
    ))
    private val meta = """{"createRequestId":"${id(1)}","name":"基地","modpackId":"${id(2)}","packVer":"1","modFingerprint":{},"hostPlayerId":"${id(3)}","capturedAtMs":1700000000000}""".encodeToByteArray()
    private val numbers = listOf(0uL, 1uL, 127uL, 128uL, 16384uL, UInt.MAX_VALUE.toULong(), ULong.MAX_VALUE)
    private val signed = listOf(Int.MIN_VALUE, -1, 0, 1, Int.MAX_VALUE)

    private fun samples(): Map<String, ByteArray> {
        val s = sortedMapOf<String, ByteArray>()
        s["numbers"] = encoded(128) {
            numbers.forEach { var64(it) }
            signed.forEach { zig(it) }
        }
        s["base"] = base.encode()
        s["target"] = target.encode()
        s["delta"] = delta.encode()
        s["manifestSha1"] = target.version().digest
        s["changesSha1"] = delta.digest()
        val info = UploadInfo(id(7), id(3), 1700000000000uL, "{}".encodeToByteArray())
        for ((key, h) in mapOf(
            "initial" to Envelope.Initial(meta, base.copy(host = zeroId, sequence = 1u)),
            "patch" to Envelope.Patch(delta), "upload" to Envelope.Upload(info, delta)
        )) {
            val stream = ByteArrayOutputStream()
            val hash = h.encode(stream, if (key == "initial") null else base, ::source).getOrThrow()
            if (key == "upload") s["uploadSha1"] = hash
            s[key] = stream.toByteArray()
        }
        s["world"] = encoded(4096) { writeWorld(this, target, ::source).getOrThrow() }
        s["sync"] = SyncRequest(Mode.Takeover, Cache.Ready, id(9), delta.base).encode()
        val entries = Entries(delta.target, listOf(0, 2, 5))
        s["entries"] = entries.encode()
        s["batch"] = encoded(4096) { entries.respond(this, target, ::source).getOrThrow() }
        return s
    }

    private fun verify(s: Map<String, ByteArray>) {
        val local = samples()
        for (k in listOf("base", "target", "delta", "manifestSha1", "changesSha1", "numbers", "sync", "entries")) {
            assertContentEquals(local.getValue(k), s.getValue(k), k)
        }
        assertEquals(base, Manifest.decode(s.getValue("base")).getOrThrow())
        assertEquals(target, Manifest.decode(s.getValue("target")).getOrThrow())
        assertEquals(target, Delta.decode(s.getValue("delta")).getOrThrow().applyTo(base).getOrThrow())
        for (type in StreamType.entries) {
            val bytes = s.getValue(type.name.lowercase())
            fun read(b: ByteArray) = Envelope.decode(b.inputStream(), type,
                if (type == StreamType.Initial) null else base, s["uploadSha1"], ::source, ::stage)
            when (val header = read(bytes).getOrThrow()) {
                is Envelope.Initial -> {
                    assertContentEquals(meta, header.meta)
                    assertEquals(base.records, header.manifest.records)
                }
                is Envelope.Upload -> {
                    assertEquals(id(7), header.info.session)
                    assertEquals(1700000000000uL, header.info.capturedAt)
                    assertEquals(delta, header.delta)
                }
                is Envelope.Patch -> assertEquals(delta, header.delta)
            }
            assertTrue(read(bytes.copyOf(bytes.size - 1)).isFailure)
            assertTrue(read(bytes + 0).isFailure)
        }
        assertEquals(target, readWorld(s.getValue("world").inputStream(), delta.target, ::stage).getOrThrow())
        assertEquals(delta.base, SyncRequest.decode(s.getValue("sync")).getOrThrow().base)
        val entries = Entries.decode(s.getValue("entries")).getOrThrow()
        entries.receive(s.getValue("batch").inputStream(), target, ::stage).getOrThrow()
    }

    @Test
    fun interoperability() {
        val s = samples()
        System.getenv("DM_V3_EXPORT")?.let { path ->
            File(path).writeText(s.entries.joinToString("") { (k, v) -> "$k=${v.toHexString()}\n" })
        }
        verify(s)
        for (name in listOf("rust", "kotlin")) {
            val lines = requireNotNull(javaClass.getResourceAsStream("/$name.txt")).bufferedReader().use { it.readLines() }
            verify(lines.associate { it.substringBefore('=') to it.substringAfter('=').hexToByteArray() })
        }
    }

    @Test
    fun malformedFields() {
        for (s in listOf("8000", "80", "ffffffffffffffffffff", "8080808010")) {
            assertFails { DataInputStream(s.hexToByteArray().inputStream()).uint() }
        }
        val r = DataInputStream(samples().getValue("numbers").inputStream())
        numbers.forEach { assertEquals(it, r.var64()) }
        signed.forEach { assertEquals(it, r.zig()) }
        r.end()
        for (p in listOf("a/../b", "c:bad", "a\\b", "/x", "NUL.cfg", "data/猪/x", "DATA", "d//f", "trailing.")) {
            assertFails(p) { target.copy(records = target.records.copy(files = target.records.files + (p to FileOp.Dir))).encode() }
        }
        val b = base.encode()
        for (i in b.indices) assertTrue(Manifest.decode(b.copyOf(i)).isFailure)
        val d = delta.encode()
        for (i in d.indices) assertTrue(Delta.decode(d.copyOf(i)).isFailure)
        assertTrue(delta.copy(target = Version(128u, id(6), ByteArray(20))).applyTo(base).isFailure)
        assertFails { unpack(pack(ByteArray(100), 3), 99) }
    }

    @Test
    fun syncAndBatchLimits() {
        for (mode in Mode.entries) for (cache in Cache.entries) {
            val request = SyncRequest(mode, cache, id(9), if (cache == Cache.Ready) delta.base else null)
            assertEquals(request, SyncRequest.decode(request.encode()).getOrThrow())
            assertTrue(SyncRequest.decode(request.encode() + 0).isFailure)
        }
        for (reply in listOf(Reply.Current, Reply.Patch(delta.target, 64), Reply.ManifestBody(delta.target), Reply.World(delta.target))) {
            val r = DataInputStream(encoded(64) { reply.write(this, 900) }.inputStream())
            val (decoded, poll) = Reply.read(r).getOrThrow()
            assertEquals(900, poll)
            assertEquals(reply.code, decoded.code)
            assertEquals(reply.target, decoded.target)
            if (decoded is Reply.Patch) assertEquals(64, decoded.count)
            r.end()
        }
        val manifest = encoded(1024) { blob(pack(target.encode(), 3), MAX_PACKED) }
        assertEquals(target, readManifestBody(DataInputStream(manifest.inputStream()), delta.target).getOrThrow())
        assertTrue(readManifestBody(DataInputStream(manifest.inputStream()), delta.base).isFailure)
        val chain = encoded(4096) { blob(samples().getValue("patch"), MAX_HISTORY) }
        val result = readPatchChain(DataInputStream(chain.inputStream()), delta.target, 1, base) { m, segment ->
            val h = Envelope.decode(segment.inputStream(), StreamType.Patch, m, null, ::source, ::stage).getOrThrow()
            (h as Envelope.Patch).delta.applyTo(m).getOrThrow()
        }
        assertEquals(target, result.getOrThrow())
        val req = Entries(delta.base, (0..255).toList())
        assertEquals(296, req.encode().size)
        assertEquals(req, Entries.decode(req.encode()).getOrThrow())
        for (indices in listOf(emptyList(), listOf(0, 0), listOf(2, 1), (0..256).toList(), listOf(100000))) {
            assertFails { Entries(delta.target, indices).encode() }
        }
        val empty = target.records.entries().indexOfFirst { it.first.obj.size == 0 }
        assertTrue(Entries(delta.target, listOf(empty)).respond(ByteArrayOutputStream(), target, ::source).isFailure)
    }

    @Test
    fun corruptionAndInvalidReuse() {
        val s = samples()
        val patch = s.getValue("patch")
        val r = DataInputStream(patch.inputStream())
        r.bytes(5)
        r.blob(MAX_PACKED)
        r.bytes(20)
        val first = patch.size - r.available()
        assertEquals(0u, r.uint())
        assertEquals(3, r.readUnsignedByte())
        r.blob(MAX_ENTRY)
        assertEquals(1u, r.uint())
        assertEquals(2, r.readUnsignedByte())
        assertEquals(0u, r.uint())
        fun read(b: ByteArray, type: StreamType, original: Manifest? = base) =
            Envelope.decode(b.inputStream(), type, original, ByteArray(20), ::source, ::stage)
        for (i in listOf(first, first + 1, first - 1)) {
            val bad = patch.copyOf()
            bad[i] = (bad[i].toInt() xor 1).toByte()
            assertTrue(read(bad, StreamType.Patch).isFailure)
        }
        var lookups = 0
        val reuse = patch.copyOf().apply {
            this[first + 1] = 2
            this[first + 2] = 0
        }
        assertTrue(Envelope.decode(reuse.inputStream(), StreamType.Patch, base, null, { lookups++; source(it) }, ::stage).isFailure)
        assertEquals(0, lookups)
        assertTrue(read(s.getValue("upload"), StreamType.Upload).isFailure)
        assertTrue(read(patch, StreamType.Patch, target).isFailure)
        val initial = s.getValue("initial")
        initial[initial.lastIndex] = (initial.last().toInt() xor 1).toByte()
        assertTrue(read(initial, StreamType.Initial, null).isFailure)
        val world = s.getValue("world")
        assertTrue(readWorld(world.copyOf(world.size - 1).inputStream(), delta.target, ::stage).isFailure)
        assertTrue(readWorld((world + pack(byteArrayOf(), 3)).inputStream(), delta.target, ::stage).isFailure)
        world[world.lastIndex] = (world.last().toInt() xor 1).toByte()
        assertTrue(readWorld(world.inputStream(), delta.target, ::stage).isFailure)
        obj(3).verify(data(3), data(3))
        assertFails { obj(3).verify(data(3), data(4)) }
    }

    @Test
    fun boundsAndDeletionRules() {
        val files = delta.records.files + ("absent" to FileOp.Delete)
        assertTrue(delta.copy(records = delta.records.copy(files = files)).applyTo(base).isFailure)
        for (op in listOf(Chunk.Meta(0u), Chunk.Delete)) {
            val slots = delta.records.groups.getValue(group) + (9 to op)
            val bad = delta.copy(records = delta.records.copy(groups = mapOf(group to slots)))
            assertTrue(bad.applyTo(base).isFailure)
        }
        assertFails { ObjectRef(0, MAX_ENTRY + 1) }
        assertFails { ObjectRef(rawHash(byteArrayOf()) xor 1, 0) }
        assertFails { Reply.Patch(delta.target, 65) }
        val tooLong = encoded(16) {
            writeBytes("DMIN\u0001")
            number(MAX_PACKED + 1)
        }
        assertTrue(Envelope.decode(tooLong.inputStream(), StreamType.Initial, null, null, ::source, ::stage).isFailure)
        val frame = pack(ByteArray(32), 3)
        assertFails { unpack(frame + frame) }
        val malformed = base.encode()
        malformed.fill(-1, 38, 41)
        assertTrue(Manifest.decode(malformed).isFailure)
    }

    @Test
    fun dictionaryFramesInteroperateWithZstd() {
        val dict = kotlin.random.Random(42).nextBytes(4096)
        val raw = dict.copyOf().apply { this[100] = 0 }
        val frame = pack(raw, 3, dict)
        assertContentEquals(raw, ZstdInputStream(frame.inputStream()).use { it.setDict(dict).readBytes() })

        val reference = ZstdCompressCtx().use { it.setChecksum(true).loadDict(dict).compress(raw) }
        assertContentEquals(raw, unpack(reference, raw.size, dict))
        assertFails { unpack(reference, raw.size - 1, dict) }
        assertFails { unpack(reference, raw.size) }
    }

    @Test
    fun streamingMultipleWorldBlocks() {
        val data = kotlin.random.Random(123).nextBytes(512 * 1024)
        val m = target.copy(records = Records(files = mapOf("large" to FileOp.Raw(ObjectRef(data)))))
        val bytes = encoded(1024 * 1024) { writeWorld(this, m) { data }.getOrThrow() }
        val input = object : java.io.ByteArrayInputStream(bytes) {
            override fun read(b: ByteArray, off: Int, len: Int) = super.read(b, off, minOf(13, len))
        }
        val decoded = readWorld(input, m.version()) { _, raw -> assertContentEquals(data, raw) }
        assertEquals(m, decoded.getOrThrow())
    }

    @Test
    fun onlyFullFramesCanBeRetained() {
        val s = samples()
        for (type in listOf(StreamType.Upload, StreamType.Patch)) {
            var kept = 0
            val stream = s.getValue(type.name.lowercase())
            Envelope.decodeFrames(stream.inputStream(), type, base, s["uploadSha1"], ::source) { k, raw, frame ->
                if (frame != null) {
                    assertContentEquals(raw, unpackFull(frame, raw.size))
                    assertTrue(stream.toHexString().contains(frame.toHexString()))
                    kept++
                }
                stage(k, raw)
            }.getOrThrow()
            assertEquals(if (type == StreamType.Upload) 2 else 1, kept)
        }
    }

    @Test
    fun emptyWorld() {
        val m = target.copy(records = Records(), sequence = UInt.MAX_VALUE)
        val bytes = encoded(1024) { writeWorld(this, m, ::source).getOrThrow() }
        assertEquals(m, readWorld(bytes.inputStream(), m.version(), ::stage).getOrThrow())
    }
}
