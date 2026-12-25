package calebxzau.mc.common2021

import calebxzau.rdi.media.Avif
import calebxzau.rdi.media.AvifCodec
import calebxzhou.rdi.mc.common.RDI
import com.mojang.blaze3d.platform.Window
import java.io.IOException
import java.nio.file.Files
import java.nio.file.Path
import javax.imageio.ImageIO
import org.lwjgl.glfw.GLFW
import org.lwjgl.glfw.GLFWImage
import org.lwjgl.system.MemoryStack
import org.lwjgl.system.MemoryUtil
import org.slf4j.LoggerFactory

/** Shared by the 1.20/1.21 clients; excluded from the legacy client and plain Java common module. */
object RdiWindow {
    private val logger = LoggerFactory.getLogger("rdi-window")
    private var initialized = false
    private var supportsIcon = false
    private var customTitle: String? = null

    @JvmStatic
    fun apply(window: Window, supportsIcon: Boolean) {
        if (initialized) return
        initialized = true
        this.supportsIcon = supportsIcon
        RDI.applyWindowProperties(
            { path ->
                if (supportsIcon) {
                    setIcon(window, readWindowIcon(path))
                } else {
                    logger.error("当前窗口平台不支持通过rdi.window.icon设置图标")
                }
            },
            { value -> setTitle(window, value) },
            { message, error -> logger.error(message, error) }
        )
    }

    @JvmStatic
    fun getTitle(): String? = customTitle

    fun setTitle(window: Window, title: String) {
        window.setTitle(title)
        customTitle = title
    }

    internal fun setIcon(window: Window, icon: WindowIcon) {
        check(supportsIcon) { "当前窗口平台不支持设置图标" }
        val pixels = MemoryUtil.memAlloc(icon.rgba.size)
        try {
            pixels.put(icon.rgba).flip()
            MemoryStack.stackPush().use { stack ->
                val images = GLFWImage.malloc(1, stack)
                images.width(icon.size).height(icon.size).pixels(pixels)
                GLFW.glfwSetWindowIcon(window.window, images)
            }
        } finally {
            MemoryUtil.memFree(pixels)
        }
    }
}

internal class WindowIcon(val size: Int, val rgba: ByteArray)

internal fun readWindowIcon(path: String): WindowIcon = readWindowIcon(Files.readAllBytes(Path.of(path)))

internal fun readWindowIcon(bytes: ByteArray): WindowIcon {
    if (AvifCodec.isAvif(bytes)) {
        val image = Avif.decode(bytes, 8192, Avif.Source.STANDARD)
        val width = image.width()
        val height = image.height()
        val size = minOf(width, height)
        if (width == height) return WindowIcon(size, image.pixels())

        val x = (width - size) / 2
        val y = (height - size) / 2
        val rgba = ByteArray(size * size * 4)
        for (row in 0 until size) {
            val start = ((y + row) * width + x) * 4
            image.pixels().copyInto(rgba, row * size * 4, start, start + size * 4)
        }
        return WindowIcon(size, rgba)
    }

    val image = ImageIO.read(bytes.inputStream()) ?: throw IOException("Unsupported window icon")
    try {
        val size = minOf(image.width, image.height)
        val x = (image.width - size) / 2
        val y = (image.height - size) / 2
        val rgba = ByteArray(Math.multiplyExact(Math.multiplyExact(size, size), 4))
        var index = 0
        for (row in 0 until size) {
            for (column in 0 until size) {
                val argb = image.getRGB(x + column, y + row)
                rgba[index++] = (argb ushr 16).toByte()
                rgba[index++] = (argb ushr 8).toByte()
                rgba[index++] = argb.toByte()
                rgba[index++] = (argb ushr 24).toByte()
            }
        }
        return WindowIcon(size, rgba)
    } finally {
        image.flush()
    }
}
