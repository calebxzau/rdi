package calebxzau.rdi.mc.zstd

import com.github.luben.zstd.Zstd
import com.github.luben.zstd.ZstdOutputStreamNoFinalizer
import java.io.ByteArrayOutputStream
import java.nio.file.Files
import java.nio.file.Path
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotSame
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue

class PrivateZstdTest {
    @Test
    fun legacyLaunchersCanOnlySupplyAnExactPublishedRuntime(@org.junit.jupiter.api.io.TempDir root: Path) {
        val source = Path.of(System.getProperty("rdi.zstd.path"))
        val prefix = when (source.fileName.toString()) {
            "zstd-jni-1.5.7-23-win_amd64.jar" -> "86dccb0868"
            "zstd-jni-1.5.7-23-linux_amd64.jar" -> "1e9cad8fd4"
            "zstd-jni-1.5.7-23-darwin_aarch64.jar" -> "52248b6440"
            else -> error("Update the legacy runtime fixtures for this classifier")
        }
        val mod = Files.copy(source, Files.createDirectories(root.resolve("mods")).resolve(source.fileName))
        assertFailsWith<IllegalStateException> { ZstdProvider.legacyRuntime(mod.toString()) }
        val dir = Files.createDirectories(root.resolve("runtime/game-runtime/$prefix"))
        val jar = Files.copy(source, dir.resolve(source.fileName))
        val cp = listOf(mod, jar).joinToString(java.io.File.pathSeparator)
        assertEquals(jar, ZstdProvider.legacyRuntime(cp))
        Files.write(jar, byteArrayOf(1))
        assertFailsWith<IllegalStateException> { ZstdProvider.legacyRuntime(cp) }
    }

    @Test
    fun usesOnlyTheRuntimeJarEvenWithAnotherZstdOnTheClasspath() {
        val reference = Zstd::class.java
        val magic = Zstd.magicNumber()
        val loader = RdiZstd.loader()
        val privateClass = loader.loadClass(reference.name)
        assertNull(loader.parent)
        assertSame(loader, privateClass.classLoader)
        assertNotSame(reference, privateClass)
        val actual = Path.of(privateClass.protectionDomain.codeSource.location.toURI())
        assertTrue(Files.isSameFile(Path.of(System.getProperty("rdi.zstd.path")), actual))
        assertEquals(magic, RdiZstd.magicNumber())
        val payload = ByteArray(8192) { it.toByte() }
        assertContentEquals(payload, RdiZstd.decompress(Zstd.compress(payload), payload.size))
        assertContentEquals(payload, Zstd.decompress(RdiZstd.compress(payload), payload.size))
        assertSame(loader, RdiZstd.loader())
    }

    @Test
    fun outputCloseDoesNotFlushAnExtraBlock() {
        val raw = ByteArray(4096) { it.toByte() }
        val actual = ByteArrayOutputStream()
        RdiZstdOutputStream(actual, 3).use { it.setChecksum(true).setWindowLog(23).write(raw) }
        val expected = ByteArrayOutputStream()
        ZstdOutputStreamNoFinalizer(expected, 3).use { it.setChecksum(true).setWindowLog(23).write(raw) }
        assertContentEquals(expected.toByteArray(), actual.toByteArray())
    }
}
