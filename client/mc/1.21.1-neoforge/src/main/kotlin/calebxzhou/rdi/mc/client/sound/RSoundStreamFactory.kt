package calebxzhou.rdi.mc.client.sound

import calebxzau.rdi.media.OpusStream
import net.minecraft.client.sounds.FiniteAudioStream
import net.minecraft.client.sounds.JOrbisAudioStream
import org.slf4j.LoggerFactory
import java.io.BufferedInputStream
import java.io.IOException
import java.io.InputStream

object RSoundStreamFactory {
    private val lgr = LoggerFactory.getLogger(RSoundStreamFactory::class.java)

    @JvmStatic
    @Throws(IOException::class)
    fun open(input: InputStream): FiniteAudioStream {
        val buffered = input as? BufferedInputStream ?: BufferedInputStream(input)
        val codec = runCatching { OpusStream.isOpus(buffered) }.getOrElse { error ->
            lgr.error("OGG格式识别失败", error)
            throw IOException("Failed to inspect OGG audio", error)
        }
        if (!codec) return JOrbisAudioStream(buffered)

        lgr.info("RDI Opus audio routed to Opus decoder")
        return OpusAudioStream(
            runCatching { OpusStream(buffered) }.getOrElse { error ->
                lgr.error("Opus OGG初始化失败", error)
                throw IOException("Failed to open Opus OGG audio", error)
            }
        )
    }
}
