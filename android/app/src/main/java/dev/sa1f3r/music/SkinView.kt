package dev.sa1f3r.music

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.media.AudioAttributes
import android.media.SoundPool
import android.net.Uri
import android.os.PowerManager
import android.util.LruCache
import android.view.HapticFeedbackConstants
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import java.io.ByteArrayInputStream
import java.net.URL
import javax.net.ssl.HttpsURLConnection
import kotlin.math.roundToInt

/**
 * The themed screens: a local page (assets/skin) over the same Rust player. Nothing is loaded
 * from the network by the page itself, every request is answered here.
 */
@SuppressLint("SetJavaScriptEnabled", "ViewConstructor")
class SkinView(context: Context, private val onBars: (Int, Int) -> Unit) : WebView(context) {
    /** The page's process was killed by the system: the view must be replaced. */
    var onGone: (() -> Unit)? = null

    private val sounds = Sounds(context)

    /** Draws the moving pictures over the page. */
    var layer: StageLayer? = null

    private val choices = context.getSharedPreferences("looks", Context.MODE_PRIVATE)

    /** Frames a second for covers and visualizers. */
    @Volatile
    var smoothness = choices.getInt("fps", 60)
        private set

    @Volatile
    private var size = ""

    /** Pictures of the lists, so scrolling back does not read the files again. */
    private val pictures = object : LruCache<String, ByteArray>(6 * 1024 * 1024) {
        override fun sizeOf(key: String, value: ByteArray) = value.size
    }

    init {
        // The colour of the theme behind shows through until the page is drawn.
        setBackgroundColor(Color.TRANSPARENT)
        alpha = HIDDEN
        overScrollMode = OVER_SCROLL_NEVER
        isVerticalScrollBarEnabled = false
        isHorizontalScrollBarEnabled = false
        settings.apply {
            javaScriptEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            blockNetworkLoads = true
            useWideViewPort = true
            loadWithOverviewMode = true
            setSupportZoom(false)
            // The page is laid out for any screen by itself; the system font size would tear it.
            textZoom = 100
        }
        addJavascriptInterface(Bridge(), "Phone")
        webViewClient = Client()
    }

    fun open() = loadUrl("$ORIGIN/skin/index.html")

    /** The page has dressed: show it as soon as it is really drawn. */
    private fun reveal() = postVisualStateCallback(
        0,
        object : VisualStateCallback() {
            override fun onComplete(requestId: Long) {
                // An opaque page is cheaper to draw: transparency was only for the start.
                animate().alpha(1f).setDuration(200).withEndAction { setBackgroundColor(MainActivity.BG) }.start()
            }
        },
    )

    /** Back button; [nothing] runs when the page had nothing to close. */
    fun back(nothing: () -> Unit) = evaluateJavascript("App.back()") { if (it != "true") nothing() }

    fun close() {
        layer?.close()
        layer = null
        sounds.release()
        stopLoading()
        destroy()
    }

    override fun onSizeChanged(w: Int, h: Int, ow: Int, oh: Int) {
        super.onSizeChanged(w, h, ow, oh)
        val d = resources.displayMetrics.density
        size = "${(w / d).toInt()} ${(h / d).toInt()}"
    }

    @Suppress("unused")
    private inner class Bridge {
        @JavascriptInterface
        fun since(rev: Double): String? = Native.skinSince(rev.toLong())

        @JavascriptInterface
        fun command(json: String) = Native.skinCommand(json)

        @JavascriptInterface
        fun heard(): String = Native.skinSound()

        /** The phone saves power: pictures move at half the speed. */
        @JavascriptInterface
        fun saving(): Boolean = context.getSystemService(PowerManager::class.java).isPowerSaveMode

        /** The click of a knob under the finger; the phone's own setting decides whether it is felt. */
        @JavascriptInterface
        fun tick(strong: Boolean) {
            post { performHapticFeedback(if (strong) HapticFeedbackConstants.CONTEXT_CLICK else HapticFeedbackConstants.CLOCK_TICK) }
        }

        /** What the phone draws over the page now, null for nothing (app.js, lend). */
        @JavascriptInterface
        fun stage(json: String?) {
            layer?.show(json)
        }

        /** Angle and speed of the record, to go on from the same place. */
        @JavascriptInterface
        fun place(): String = layer?.place() ?: "0 0"

        @JavascriptInterface
        fun fps(): Int = smoothness

        @JavascriptInterface
        fun fpsMost(): Int = display?.supportedModes?.maxOf { it.refreshRate }?.roundToInt() ?: 60

        @JavascriptInterface
        fun setFps(value: Int) {
            smoothness = value.coerceIn(30, 120)
            choices.edit().putInt("fps", smoothness).apply()
        }

        /** Size of the page in dp: "width height". */
        @JavascriptInterface
        fun size(): String = size

        @JavascriptInterface
        fun sound(theme: String, play: Boolean) = sounds.play(theme, play)

        /** Colours above and below the page, under the status bar and the navigation bar. */
        @JavascriptInterface
        fun bars(top: String, bottom: String) {
            val colors = runCatching { Color.parseColor(top) to Color.parseColor(bottom) }.getOrNull() ?: return
            post {
                onBars(colors.first, colors.second)
                if (alpha == HIDDEN) reveal()
            }
        }
    }

    private inner class Client : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = true

        override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse {
            val url = request.url
            val path = url.path.orEmpty()
            return runCatching {
                when {
                    !url.toString().startsWith("$ORIGIN/") || ".." in path -> null
                    path.startsWith("/cover/") -> cover(path.removePrefix("/cover/"), url.getQueryParameter("s"))
                    path == "/thumb" -> url.getQueryParameter("u")?.let(::thumb)
                    path.startsWith("/skin/") -> asset(path.removePrefix("/"))
                    else -> null
                }
            }.getOrNull() ?: WebResourceResponse("text/plain", null, 404, "Not Found", emptyMap(), ByteArrayInputStream(ByteArray(0)))
        }

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            onGone?.invoke()
            return true
        }
    }

    private fun asset(path: String): WebResourceResponse {
        val type = when (path.substringAfterLast('.')) {
            "html" -> "text/html"
            "js" -> "text/javascript"
            "css" -> "text/css"
            "svg" -> "image/svg+xml"
            "woff2" -> "font/woff2"
            else -> "text/plain"
        }
        return WebResourceResponse(type, "utf-8", context.assets.open(path))
    }

    private fun picture(bytes: ByteArray): WebResourceResponse {
        val png = bytes.size > 4 && bytes[1] == 'P'.code.toByte() && bytes[2] == 'N'.code.toByte()
        val headers = mapOf("Cache-Control" to "max-age=300")
        return WebResourceResponse(if (png) "image/png" else "image/jpeg", null, 200, "OK", headers, ByteArrayInputStream(bytes))
    }

    private fun cover(id: String, side: String?): WebResourceResponse? {
        val pixels = side?.toIntOrNull()?.coerceIn(32, 1024) ?: 200
        val key = "$id/$pixels"
        val bytes = pictures.get(key) ?: Native.cover(id, pixels)?.also { pictures.put(key, it) }
        // The player draws its own picture for a track without a cover, lists show a note.
        return bytes?.let(::picture) ?: if (pixels < 600) asset("skin/note.svg") else null
    }

    /** Covers of YouTube results, only from Google's picture servers. */
    private fun thumb(address: String): WebResourceResponse? {
        pictures.get(address)?.let { return picture(it) }
        val uri = Uri.parse(address)
        val host = uri.host.orEmpty()
        if (uri.scheme != "https" || THUMBS.none { host == it || host.endsWith(".$it") }) return null
        val connection = URL(address).openConnection() as HttpsURLConnection
        try {
            connection.connectTimeout = 8000
            connection.readTimeout = 8000
            connection.instanceFollowRedirects = false
            if (connection.responseCode != 200 || connection.contentLength > 2_000_000) return null
            val bytes = connection.inputStream.use { it.readBytes() }
            pictures.put(address, bytes)
            return picture(bytes)
        } finally {
            connection.disconnect()
        }
    }

    /** Quiet answers to taps: two short sounds per theme, no audio focus, silent with the ringer off. */
    private class Sounds(private val context: Context) {
        private var pool: SoundPool? = null
        private var theme = ""
        private var key = 0
        private var play = 0

        @Synchronized
        fun play(theme: String, big: Boolean) {
            if (!theme.all { it in 'a'..'z' }) return
            val pool = pool ?: SoundPool.Builder().setMaxStreams(3).setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_ASSISTANCE_SONIFICATION)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                    .build(),
            ).build().also { made ->
                pool = made
                // The very first tap of a theme sounds as soon as its file is read.
                made.setOnLoadCompleteListener { p, id, status -> if (status == 0 && id == wanted) start(p, id) }
            }
            if (theme != this.theme) {
                pool.unload(key)
                pool.unload(play)
                this.theme = theme
                key = load(pool, "${theme}_key")
                play = load(pool, "${theme}_play")
                wanted = if (big) play else key
                return
            }
            wanted = 0
            start(pool, if (big) play else key)
        }

        @Volatile
        private var wanted = 0

        private fun start(pool: SoundPool, id: Int) {
            pool.play(id, 1f, 1f, 1, 0, 1f)
        }

        private fun load(pool: SoundPool, name: String): Int =
            runCatching { context.assets.openFd("sounds/$name.wav").use { pool.load(it, 1) } }.getOrDefault(0)

        @Synchronized
        fun release() {
            pool?.release()
            pool = null
            theme = ""
        }
    }

    companion object {
        /** Not zero: a fully transparent view is never drawn, and the page would wait for that. */
        private const val HIDDEN = 0.01f
        private const val ORIGIN = "https://appassets.androidplatform.net"
        private val THUMBS = listOf("ytimg.com", "googleusercontent.com", "ggpht.com", "sndcdn.com")

        /** The page needs Chrome 99 or newer inside the phone's WebView. */
        private const val CHROME = 99

        /** The view, or null when this phone's WebView is missing or too old. */
        fun create(context: Context, onBars: (Int, Int) -> Unit): SkinView? = runCatching {
            val view = SkinView(context, onBars)
            val version = Regex("Chrome/(\\d+)").find(view.settings.userAgentString)?.groupValues?.get(1)?.toIntOrNull() ?: 0
            if (version >= CHROME) view else null.also { view.close() }
        }.getOrNull()
    }
}
