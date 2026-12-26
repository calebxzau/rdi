package calebxzhou.rdi.mc.common2.mcp.model

import kotlinx.serialization.Serializable

/** One clickable element of the open screen, in GUI-scaled coordinates. */
@Serializable
data class ScreenWidget(
    val id: Int,
    val type: String,
    val text: String,
    val x: Int,
    val y: Int,
    val width: Int,
    val height: Int,
    val active: Boolean,
    val visible: Boolean,
    val focused: Boolean = false,
    /** Edit box text, checkbox state, or similar current value. */
    val value: String? = null,
)

@Serializable
data class ScreenSnapshot(
    /** Changes whenever the screen or its set of widgets changes; widget ids are only valid for this version. */
    val version: Long,
    /** Screen class name, or null when no screen is open. */
    val screen: String?,
    val title: String,
    val guiWidth: Int,
    val guiHeight: Int,
    /** Screenshot pixels divided by this give GUI coordinates. */
    val guiScale: Double,
    val widgets: List<ScreenWidget>,
)

@Serializable
data class ScreenClickQ(
    val version: Long,
    val widget: Int,
    val button: Int = 0,
)

@Serializable
data class ScreenClickAtQ(
    val x: Double,
    val y: Double,
    val button: Int = 0,
)

@Serializable
data class ScreenTypeQ(
    val version: Long,
    val widget: Int,
    val text: String,
    val replace: Boolean = true,
)

@Serializable
enum class ScreenKey(val glfwCode: Int) {
    Escape(256),
    Enter(257),
    Tab(258),
    Backspace(259),
    Delete(261),
    Right(262),
    Left(263),
    Down(264),
    Up(265),
    PageUp(266),
    PageDown(267),
    Home(268),
    End(269),
}

@Serializable
data class ScreenKeyQ(
    val key: ScreenKey,
)

@Serializable
data class ScreenScrollQ(
    val x: Double,
    val y: Double,
    val amount: Double,
)
