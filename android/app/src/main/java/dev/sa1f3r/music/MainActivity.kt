package dev.sa1f3r.music

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.Settings
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.widget.LinearLayout
import android.widget.TextView

class MainActivity : Activity() {
    private var terminal: TerminalView? = null
    private val font: Typeface by lazy { Fonts.regular(this) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.statusBarColor = BG
        window.navigationBarColor = BG
    }

    override fun onResume() {
        super.onResume()
        if (!hasStorage()) {
            showStorageRequest()
            return
        }
        if (terminal == null) startPlayer()
        Updater.onResume(this)
    }

    override fun onStop() {
        super.onStop()
        Updater.onStop(this)
    }

    override fun onPause() {
        super.onPause()
        Updater.onPause()
        if (terminal != null) Native.save()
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

    private fun startPlayer() {
        Native.ensureInit(this)
        YtDlp.start(this)
        Updater.start(this)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 2)
        }
        startForegroundService(Intent(this, PlayerService::class.java))

        val term = TerminalView(this).apply {
            onFinished = {
                stopService(Intent(this@MainActivity, PlayerService::class.java))
                finishAndRemoveTask()
            }
        }
        terminal = term
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(BG)
            fitsSystemWindows = false
            setOnApplyWindowInsetsListener { v, insets ->
                val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.ime() or WindowInsets.Type.displayCutout())
                v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
                insets
            }
        }
        root.addView(term, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        // Arrows, Esc and Enter for typing in the player's fields; hidden while not typing.
        val keys = extraKeys(term).apply { visibility = View.GONE }
        root.addView(keys)
        term.onKeyboard = { typing -> keys.visibility = if (typing) View.VISIBLE else View.GONE }
        setContentView(root)
        term.requestFocus()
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

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        // Back is Esc, as on the PC: closes overlays and returns to the list view.
        if (terminal != null) Native.key("esc", 0) else super.onBackPressed()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK && event.action == KeyEvent.ACTION_UP && terminal != null) {
            Native.key("esc", 0)
            return true
        }
        if (event.keyCode == KeyEvent.KEYCODE_BACK && terminal != null) return true
        return super.dispatchKeyEvent(event)
    }

    companion object {
        val BG = Color.rgb(12, 12, 12)
        val KEYS_BG = Color.rgb(20, 22, 28)
        val FG = Color.rgb(204, 204, 204)
        val DIM = Color.rgb(110, 118, 132)
        val CYAN = Color.rgb(58, 150, 221)
    }
}
