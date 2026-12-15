package calebxzhou.rdi.mc.client.sound

import calebxzau.rdi.media.OpusStream
import net.minecraft.client.sounds.FiniteAudioStream
import java.nio.ByteBuffer
import javax.sound.sampled.AudioFormat

class OpusAudioStream(
    private val stream: OpusStream
) : FiniteAudioStream {
    private val format = AudioFormat(
        OpusStream.SAMPLE_RATE.toFloat(),
        16,
        stream.channels(),
        true,
        false
    )

    override fun getFormat(): AudioFormat = format

    override fun read(size: Int): ByteBuffer = stream.read(size)

    override fun readAll(): ByteBuffer = stream.readAll()

    override fun close() = stream.close()
}
