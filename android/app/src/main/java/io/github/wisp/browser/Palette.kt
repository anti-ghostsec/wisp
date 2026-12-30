package io.github.wisp.browser

import android.app.Activity
import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.view.WindowInsetsController
import android.widget.Button

/**
 * Wisp's own colours, light or dark: as *Dark browser* says, or as the phone
 * is until that's been chosen. Pages are left as their sites make them.
 */
class Palette(val dark: Boolean) {
    val background = if (dark) Color.rgb(0x12, 0x12, 0x14) else Color.WHITE
    val bar = if (dark) Color.rgb(0x2a, 0x2a, 0x2f) else Color.rgb(0xc0, 0xc0, 0xc0)
    val field = if (dark) Color.rgb(0x1c, 0x1c, 0x20) else Color.WHITE
    val text = if (dark) Color.rgb(0xec, 0xec, 0xee) else Color.BLACK
    val dim = if (dark) Color.rgb(0xb4, 0xb4, 0xba) else Color.DKGRAY
    val faint = if (dark) Color.rgb(0x8a, 0x8a, 0x90) else Color.GRAY
    val notice = if (dark) Color.rgb(0x3b, 0x35, 0x20) else Color.rgb(0xff, 0xff, 0xe1)
    val button = if (dark) Color.rgb(0x5a, 0x59, 0x5b) else Color.rgb(0xd6, 0xd7, 0xd7)
    val error = if (dark) Color.rgb(0xff, 0x85, 0x85) else Color.rgb(0xb0, 0, 0)

    /** Android's own look for menus and dialogs, to match. */
    val theme = if (dark) android.R.style.Theme_Material_NoActionBar else android.R.style.Theme_Material_Light_NoActionBar

    /** A button made under the other theme, in these colours. */
    fun dress(button: Button) {
        button.setTextColor(text)
        button.backgroundTintList = ColorStateList.valueOf(this.button)
    }

    /** The theme, and Android's bars' icons light on dark or dark on light. */
    fun apply(activity: Activity) {
        activity.setTheme(theme)
        if (Build.VERSION.SDK_INT >= 30) {
            val light = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            // Through the window's view, made now if it isn't yet: before
            // super.onCreate some phones (Motorola, Android 14) have none,
            // and asking the window alone crashes. Only the bars' icons,
            // so never worth Wisp not starting.
            runCatching { activity.window.decorView.windowInsetsController?.setSystemBarsAppearance(if (dark) 0 else light, light) }
        }
    }

    companion object {
        /**
         * *Dark browser*, desktop Wisp's `dark_ui`. Kept with the phone's own
         * settings: the window is drawn before the core's can be read.
         */
        private const val DARK = "dark_browser"

        fun of(context: Context): Palette {
            val night = (context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
            return Palette(Engine.prefs(context).getBoolean(DARK, night))
        }

        /** Dark or light from now on, whatever the phone is. */
        fun choose(context: Context, dark: Boolean) = Engine.prefs(context).edit().putBoolean(DARK, dark).apply()
    }
}
