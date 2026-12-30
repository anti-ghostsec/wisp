package io.github.wisp.browser

import android.app.Activity
import android.app.Dialog
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.text.Editable
import android.text.TextUtils
import android.text.TextWatcher
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.BaseAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.TextView
import uniffi.wisp_ffi.Visit
import java.text.DateFormat
import java.util.Calendar
import java.util.Date

/**
 * History, over the whole screen: the pages by day, a search, and Clear.
 * A window of the browser's own, not a screen beside it, so it goes away
 * with it: Wisp's lock can't be passed by leaving this open.
 */
class HistoryScreen(
    private val activity: Activity,
    private val palette: Palette,
    visits: List<Visit>,
    private val open: (String) -> Unit,
    private val clear: () -> Unit,
) : Dialog(activity, palette.theme) {
    /** A page as shown: the words, worked out once. */
    private class Page(val url: String, val title: String, val time: String, val day: String, val letter: String, val color: Int) {
        val searched = "$title\n$url".lowercase()
    }

    private val pages = visits.let { all ->
        val dates = DateFormat.getDateInstance(DateFormat.FULL)
        val times = DateFormat.getTimeInstance(DateFormat.SHORT)
        val today = dates.format(Date())
        val yesterday = dates.format(Calendar.getInstance().apply { add(Calendar.DAY_OF_YEAR, -1) }.time)
        all.map { v ->
            val at = Date(v.last * 1000)
            val day = when (val d = dates.format(at)) {
                today -> "Today"
                yesterday -> "Yesterday"
                else -> d
            }
            val host = hostOf(v.url)
            Page(v.url, v.title.ifEmpty { v.url }, times.format(at), day, host.take(1).uppercase().ifEmpty { "?" }, colorOf(host))
        }
    }

    /** What's listed: a day's name (String), then its pages. */
    private var rows: List<Any> = emptyList()
    private lateinit var none: TextView

    private fun dp(n: Int) = (n * activity.resources.displayMetrics.density).toInt()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (!screenshotsAllowed(activity)) window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        val root = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(palette.background)
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        }
        val head = LinearLayout(activity).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(16), dp(12), dp(8), dp(4))
        }
        head.addView(text("History", 22f, palette.text), LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        head.addView(Button(activity).apply { text = "Clear"; setOnClickListener { askClear() } })
        head.addView(Button(activity).apply { text = "Close"; setOnClickListener { dismiss() } })
        root.addView(head)
        root.addView(EditText(activity).private().apply {
            hint = "Search history"
            isSingleLine = true
            setTextColor(palette.text)
            setHintTextColor(palette.faint)
            background = rounded(palette.field, 12).apply { setStroke(dp(1), palette.faint) }
            setPadding(dp(14), dp(11), dp(14), dp(11))
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) = show(s?.toString().orEmpty())
                override fun afterTextChanged(s: Editable?) = Unit
            })
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            setMargins(dp(16), dp(4), dp(16), dp(8))
        })
        none = text("Nothing matches.", 15f, palette.dim).apply { setPadding(dp(16), dp(16), dp(16), dp(16)) }
        root.addView(none)
        root.addView(ListView(activity).apply {
            divider = null
            adapter = this@HistoryScreen.adapter
            setOnItemClickListener { _, _, i, _ ->
                (rows.getOrNull(i) as? Page)?.let { dismiss(); open(it.url) }
            }
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        // Clear of Android's bars and the keyboard.
        root.setOnApplyWindowInsetsListener { v, insets ->
            if (Build.VERSION.SDK_INT >= 30) {
                val b = insets.getInsets(android.view.WindowInsets.Type.systemBars() or android.view.WindowInsets.Type.ime())
                v.setPadding(b.left, b.top, b.right, b.bottom)
            }
            insets
        }
        setContentView(root)
        window?.apply {
            setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            // The list first: the keyboard only once the search is touched.
            setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN or WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        }
        show("")
    }

    private fun show(search: String) {
        val wanted = search.trim().lowercase()
        rows = buildList {
            var day = ""
            for (p in pages) {
                if (wanted.isNotEmpty() && wanted !in p.searched) continue
                if (p.day != day) add(p.day)
                day = p.day
                add(p)
            }
        }
        none.visibility = if (rows.isEmpty()) View.VISIBLE else View.GONE
        adapter.notifyDataSetChanged()
    }

    private fun askClear() {
        SecureDialog(activity)
            .setTitle("Clear history?")
            .setMessage("Every page listed here is forgotten.")
            .setPositiveButton("Clear") { _, _ -> dismiss(); clear() }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun text(s: String, size: Float, color: Int) = TextView(activity).apply { text = s; textSize = size; setTextColor(color) }

    private fun rounded(color: Int, radius: Int) = GradientDrawable().apply { setColor(color); cornerRadius = dp(radius).toFloat() }

    /** A page's row, kept to be filled in again as the list scrolls. */
    private inner class Row {
        val tile = text("", 16f, Color.WHITE).apply { gravity = Gravity.CENTER; importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
        val title = line(16f, palette.text)
        val address = line(13f, palette.dim)
        val time = text("", 13f, palette.dim)
        val view = LinearLayout(activity).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(16), dp(9), dp(16), dp(9))
            addView(tile, LinearLayout.LayoutParams(dp(38), dp(38)))
            addView(LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                addView(title)
                addView(address)
            }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply { setMargins(dp(12), 0, dp(12), 0) })
            addView(time)
            tag = this@Row
        }

        private fun line(size: Float, color: Int) = text("", size, color).apply { isSingleLine = true; ellipsize = TextUtils.TruncateAt.END }
    }

    private val adapter = object : BaseAdapter() {
        override fun getCount() = rows.size
        override fun getItem(position: Int) = rows[position]
        override fun getItemId(position: Int) = position.toLong()
        override fun getViewTypeCount() = 2
        override fun getItemViewType(position: Int) = if (rows[position] is Page) 1 else 0
        override fun areAllItemsEnabled() = false
        override fun isEnabled(position: Int) = rows[position] is Page

        override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
            val p = rows[position] as? Page
                ?: return ((convertView as? TextView) ?: text("", 14f, palette.dim).apply { setPadding(dp(16), dp(18), dp(16), dp(6)) })
                    .apply { text = rows[position] as String }
            val row = convertView?.tag as? Row ?: Row()
            row.tile.text = p.letter
            row.tile.background = rounded(p.color, 10)
            row.title.text = p.title
            row.address.text = p.url
            row.time.text = p.time
            return row.view
        }
    }

    private companion object {
        fun hostOf(url: String) =
            url.substringAfter("://").substringBefore('/').substringBefore('?').substringBefore('#').substringAfterLast('@').substringBefore(':').lowercase().removePrefix("www.")

        /** The colour the Bookmarks and Passwords pages give a site: hsl(hue 48% 42%). */
        fun colorOf(host: String): Int {
            val hue = host.codePoints().toArray().fold(0) { h, c -> (h * 31 + c) % 360 }
            return Color.HSVToColor(floatArrayOf(hue.toFloat(), 0.649f, 0.622f))
        }
    }
}
