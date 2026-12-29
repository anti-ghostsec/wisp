package io.github.wisp.browser

import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import java.io.File
import java.util.concurrent.Executors

/**
 * Files chosen for a page (`<input type=file>`). Android lends Wisp a file as
 * a content:// address, but Gecko only takes a path, and turns the address
 * into the file's place in the phone's storage, which Wisp isn't allowed to
 * read (it asks for no storage permission): the page then gets an empty file
 * or none, and no upload works. So the file is copied to Wisp's own cache,
 * which only Wisp can read, and the page is given the copy. Copies go when
 * their tab closes or unloads, and any left over when Wisp next starts.
 */
object Uploads {
    private val io = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var next = 0L

    private fun dir(context: Context) = File(context.cacheDir, "uploads")

    private fun dir(context: Context, tab: Long) = File(dir(context), tab.toString())

    /** What a Wisp that was killed left. Before any tab opens. */
    fun clear(context: Context) = io.execute { dir(context).deleteRecursively() }

    /** The tab's page is gone, and its files with it. */
    fun forget(context: Context, tab: Long) = io.execute { dir(context, tab).deleteRecursively() }

    /** Copy [uris] for a page in [tab]; [done] is called on the UI thread. */
    fun copy(context: Context, tab: Long, uris: List<Uri>, done: (Result<List<Uri>>) -> Unit) {
        val app = context.applicationContext
        io.execute {
            // A folder each: two files can have the same name.
            val folders = mutableListOf<File>()
            val result = runCatching {
                uris.map { uri ->
                    // Only what another app lends: never an address for a
                    // file of Wisp's own, which that app couldn't read itself.
                    val own = uri.authority.orEmpty().substringAfterLast('@').startsWith(app.packageName)
                    if (uri.scheme != "content" || own) error("it isn't a file another app shared")
                    val folder = File(dir(app, tab), (next++).toString()).also { folders += it }
                    if (!folder.mkdirs()) error("no room for a copy")
                    val file = File(folder, name(app, uri))
                    val input = app.contentResolver.openInputStream(uri) ?: error("it can't be opened")
                    input.use { i -> file.outputStream().use { o -> i.copyTo(o, 256 * 1024) } }
                    Uri.fromFile(file)
                }
            }
            if (result.isFailure) folders.forEach { it.deleteRecursively() }
            main.post { done(result) }
        }
    }

    /** The file's own name, which sites show and check the ending of. */
    private fun name(context: Context, uri: Uri): String {
        val resolver = context.contentResolver
        val given = runCatching {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) c.getString(0) else null
            }
        }.getOrNull()
        // Never a path: another app chose this name.
        var name = given.orEmpty().replace(Regex("[/\\\\\\x00-\\x1f]"), "_").trim()
        if (name.isEmpty() || name == "." || name == "..") name = "file"
        // Gecko tells a file's type from its ending.
        if (!name.contains('.')) {
            resolver.getType(uri)?.let { MimeTypeMap.getSingleton().getExtensionFromMimeType(it) }?.let { name += ".$it" }
        }
        // Android's limit is 255 bytes; the ending is kept.
        val ending = name.substringAfterLast('.', "").let { if (it.isEmpty() || it.length > 10) "" else ".$it" }
        var stem = name.removeSuffix(ending)
        while ((stem + ending).toByteArray().size > 200) stem = stem.dropLast(1)
        return stem + ending
    }
}
