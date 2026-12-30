package dev.sa1f3r.music

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import java.io.File

class MainActivity : Activity() {
    /** The whole screen; one of [terminal] and [skin] is inside, by the chosen theme. */
    private var root: LinearLayout? = null
    private var terminal: TerminalView? = null
    private var skin: SkinView? = null
    /** How the app looked last time, to start in the same colours at once. */
    private val looks by lazy { getSharedPreferences("looks", MODE_PRIVATE) }
    private val clock = Handler(Looper.getMainLooper())
    private val font: Typeface by lazy { Fonts.regular(this) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.statusBarColor = BG
        window.navigationBarColor = BG
        // The manifest starts upright, so that a lying phone does not turn the screen twice.
        holdUpright()
    }

    override fun onResume() {
        super.onResume()
        if (!hasStorage()) {
            showStorageRequest()
            return
        }
        if (root == null) startPlayer()
        Native.visible(true)
        skin?.onResume()
        clock.removeCallbacks(watch)
        watch.run()
        Updater.onResume(this)
    }

    override fun onStop() {
        super.onStop()
        clock.removeCallbacks(watch)
        if (root != null) Native.visible(false)
        skin?.onPause()
        Updater.onStop(this)
    }

    override fun onPause() {
        super.onPause()
        Updater.onPause()
        if (root != null) Native.save()
    }

    override fun onDestroy() {
        super.onDestroy()
        skin?.close()
        skin = null
    }

    private fun hasStorage(): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            checkSelfPermission(Manifest.permission.READ_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED &&
                checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED
        }

    /** The player reads and writes music folders by path, like on the PC: it needs all-files access. */
    private fun showStorageRequest() {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(BG)
            gravity = Gravity.CENTER
            setPadding(48, 48, 48, 48)
        }
        box.addView(label("─".repeat(32), DIM))
        box.addView(label("  my music cli — доступ к файлам", Color.WHITE))
        box.addView(label("─".repeat(32), DIM))
        box.addView(
            label(
                "\nПлеер читает папку с музыкой (обложки, .lrc рядом с треками) " +
                    "и сохраняет скачанное с YouTube прямо в неё, как на ПК. " +
                    "Для этого Android просит разрешить доступ ко всем файлам.\n",
                FG,
            ),
        )
        box.addView(
            label("[ открыть настройки доступа ]", CYAN).apply {
                setPadding(0, 24, 0, 24)
                setOnClickListener { requestStorage() }
            },
        )
        setContentView(box)
    }

    private fun requestStorage() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val intent = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:$packageName"))
            runCatching { startActivity(intent) }.onFailure {
                startActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
            }
        } else {
            requestPermissions(arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.WRITE_EXTERNAL_STORAGE), 1)
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<String>, results: IntArray) {
        super.onRequestPermissionsResult(code, permissions, results)
        // Refused for good: Android no longer asks, only its settings can allow it.
        if (code == 1 && !hasStorage() && permissions.none(::shouldShowRequestPermissionRationale)) {
            startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$packageName")))
        }
    }

    private fun startPlayer() {
        // Read by the player long ago; the session is kept in its own file.
        File(noBackupFilesDir, "youtube-cookies.txt").delete()
        Native.ensureInit(this)
        YtDlp.start(this)
        Updater.start(this)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 2)
        }
        startForegroundService(Intent(this, PlayerService::class.java))

        if (!Native.running()) Native.start(80, 40)
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(BG)
        }
        ViewCompat.setOnApplyWindowInsetsListener(box) { v, insets ->
            val types = WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime() or WindowInsetsCompat.Type.displayCutout()
            val bars = insets.getInsets(types)
            v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            insets
        }
        root = box
        setContentView(box)
        if (looks.getBoolean(THEMED, true)) {
            paintBars(looks.getInt(TOP, WOOD), looks.getInt(BOTTOM, WOOD))
            // The page takes longest to start: do not wait until the player has read its settings.
            showSkin()
        }
    }

    /** Looks after the player: the chosen theme, requests to the phone, the end. */
    private val watch = object : Runnable {
        override fun run() {
            Native.finished()?.let { why ->
                if (why != "quit") Toast.makeText(this@MainActivity, "Плеер остановился: $why", Toast.LENGTH_LONG).show()
                stopService(Intent(this@MainActivity, PlayerService::class.java))
                finishAndRemoveTask()
                return
            }
            when (Native.request()) {
                "sign-in" -> startActivity(Intent(this@MainActivity, LoginActivity::class.java))
                "update" -> Updater.tapped(this@MainActivity)
                "update-auto" -> Updater.check(this@MainActivity, manual = false)
            }
            when (Native.theme()) {
                "" -> {}
                "terminal" -> if (terminal == null) showTerminal()
                else -> if (skin == null) showSkin()
            }
            clock.postDelayed(this, 250)
        }
    }

    private fun showTerminal() {
        val root = root ?: return
        root.removeAllViews()
        skin?.close()
        skin = null
        looks.edit().putBoolean(THEMED, false).apply()
        paintBars(BG, BG)
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        val term = TerminalView(this)
        terminal = term
        root.addView(term, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        // Arrows, Esc and Enter for typing in the player's fields; hidden while not typing.
        val keys = extraKeys(term).apply { visibility = View.GONE }
        root.addView(keys)
        term.onKeyboard = { typing -> keys.visibility = if (typing) View.VISIBLE else View.GONE }
        term.requestFocus()
    }

    private fun showSkin() {
        val root = root ?: return
        val view = SkinView.create(this) { top, bottom ->
            paintBars(top, bottom)
            looks.edit().putInt(TOP, top).putInt(BOTTOM, bottom).apply()
        }
        if (view == null) {
            Toast.makeText(this, "Для новых тем обнови «Android System WebView» в Google Play", Toast.LENGTH_LONG).show()
            Native.skinCommand("""{"do":"theme","value":"terminal"}""")
            return
        }
        root.removeAllViews()
        terminal = null
        skin = view
        // The page and, over it, the pictures the phone draws itself.
        val both = FrameLayout(this)
        both.addView(view, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        view.layer = StageLayer(view, both)
        view.onGone = {
            root.removeView(both)
            view.close()
            if (skin === view) skin = null
        }
        looks.edit().putBoolean(THEMED, true).apply()
        holdUpright()
        root.addView(both, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        view.open()
        view.requestFocus()
    }

    /** Phones stay upright: the themes are drawn for a tall screen. Tablets turn freely. */
    private fun holdUpright() {
        requestedOrientation = if (resources.configuration.smallestScreenWidthDp < 600) {
            ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        } else {
            ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        }
    }

    /** The space under the system bars continues the screen. */
    @Suppress("DEPRECATION") // Ignored since Android 15, where the root view shows through.
    private fun paintBars(top: Int, bottom: Int) {
        val root = root ?: return
        // The bottom colour lies only under the navigation bar: the rest is seen while the page starts.
        root.background = object : Drawable() {
            private val paint = Paint()

            override fun draw(canvas: Canvas) {
                val b = bounds
                val edge = (b.bottom - root.paddingBottom).toFloat()
                canvas.drawRect(b.left.toFloat(), b.top.toFloat(), b.right.toFloat(), edge, paint.apply { color = top })
                canvas.drawRect(b.left.toFloat(), edge, b.right.toFloat(), b.bottom.toFloat(), paint.apply { color = bottom })
            }

            override fun setAlpha(alpha: Int) {}

            override fun setColorFilter(filter: ColorFilter?) {}

            @Deprecated("Deprecated in Java")
            override fun getOpacity() = PixelFormat.OPAQUE
        }
        window.statusBarColor = top
        window.navigationBarColor = bottom
        WindowCompat.getInsetsController(window, root).apply {
            isAppearanceLightStatusBars = Color.luminance(top) > 0.3f
            isAppearanceLightNavigationBars = Color.luminance(bottom) > 0.3f
        }
    }

    /** Keys the player uses that a phone keyboard lacks (like the Termux extra keys row). */
    private fun extraKeys(term: TerminalView): View {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setBackgroundColor(KEYS_BG)
        }
        val keys = listOf(
            "esc" to "esc", "tab" to "tab", "←" to "left", "↓" to "down", "↑" to "up",
            "→" to "right", "⏎" to "enter", "⌨" to "",
        )
        for ((label, key) in keys) {
            row.addView(
                TextView(this).apply {
                    text = label
                    typeface = font
                    textSize = 14f
                    setTextColor(FG)
                    gravity = Gravity.CENTER
                    setPadding(0, 22, 0, 22)
                    isClickable = true
                    setBackgroundResource(android.R.drawable.list_selector_background)
                    setOnClickListener {
                        if (key.isEmpty()) term.toggleKeyboard() else Native.key(key, 0)
                    }
                },
                LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f),
            )
        }
        return row
    }

    private fun label(text: String, color: Int) = TextView(this).apply {
        this.text = text
        typeface = font
        textSize = 14f
        setTextColor(color)
    }

    /** Back closes what is open. In the terminal it is Esc, as on the PC. */
    private fun back() {
        val page = skin
        when {
            page != null -> page.back { moveTaskToBack(true) }
            terminal != null -> Native.key("esc", 0)
            else -> finish()
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() = back()

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK && root != null) {
            if (event.action == KeyEvent.ACTION_UP) back()
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    companion object {
        private const val THEMED = "themed"
        private const val TOP = "top"
        private const val BOTTOM = "bottom"
        private val WOOD = Color.rgb(0x6e, 0x42, 0x26)
        val BG = Color.rgb(12, 12, 12)
        val KEYS_BG = Color.rgb(20, 22, 28)
        val FG = Color.rgb(204, 204, 204)
        val DIM = Color.rgb(110, 118, 132)
        val CYAN = Color.rgb(58, 150, 221)
    }
}
