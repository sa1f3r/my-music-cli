package dev.sa1f3r.music

import android.content.Context
import android.os.Environment
import java.io.File

/** The desktop player (Rust, src/ in the repo) running inside the app: android/jni/src/lib.rs. */
object Native {
    init {
        System.loadLibrary("music")
    }

    external fun init(context: Context, home: String, config: String, music: String): Int
    external fun start(cols: Int, rows: Int)
    external fun running(): Boolean
    external fun resize(cols: Int, rows: Int)

    /** kind: 0 down, 1 up, 2 drag, 3 wheel up, 4 wheel down. */
    external fun touch(kind: Int, col: Int, row: Int)

    /** name: one character or enter/esc/tab/backspace/left/right/up/down/f1…; mods: 1 shift, 2 ctrl, 4 alt. */
    external fun key(name: String, mods: Int)
    external fun paste(text: String)

    /** (cols shl 16) or rows of the latest frame, 0 before the first. */
    external fun frameSize(): Int
    external fun frame(chars: IntArray, fg: IntArray, bg: IntArray, flags: ByteArray, last: Long): Long

    /** "title␁artist␁playing␁position_ms␁duration_ms" or null. */
    /** Size of a character cell in pixels (for sharp HD covers). */
    external fun cellSize(width: Int, height: Int)

    /** The last frame has a text field in focus: show the on-screen keyboard. */
    external fun keyboard(): Boolean

    /** HD images of the last frame, 7 ints each: serial, col, row, cols, rows, width px, height px. */
    external fun images(meta: IntArray): Int

    /** Premultiplied RGBA pixels of an image of the last frame. */
    external fun imagePixels(serial: Int): ByteArray?

    /** How to run the shipped yt-dlp: [python, yt-dlp, quickjs] and "NAME=value" variables. */
    external fun setYtDlp(paths: Array<String>, vars: Array<String>)

    /** The sign-in page saved the account's cookies (cookies.txt) here. */
    external fun signIn(path: String)

    /** What the updater is doing, for the settings page. */
    external fun updateStatus(status: String)

    /** The auto-update setting: -1 not known yet, 0 off, 1 on. */
    external fun autoUpdate(): Int

    /** What the player asks the app to do ("sign-in", "update", "update-auto", "theme"), once, or null. */
    external fun request(): String?

    /** The chosen look: "terminal", a themed screen, or "" until the settings are read. */
    external fun theme(): String

    /** On the screen or in the background, where only the music is looked after. */
    external fun visible(visible: Boolean)

    /** Themed screens (src/skin.rs): a command, what changed after a revision, the sound right now. */
    external fun skinCommand(json: String)
    external fun skinSince(after: Long): String?
    external fun skinSound(): String

    /** Cover of a track, JPEG or PNG. Reads files: not for the UI thread. */
    external fun cover(id: String, side: Int): ByteArray?

    external fun nowPlaying(): String?
    external fun save()
    /** Pause (false) or resume (true): audio focus, never a toggle. */
    external fun setPlaying(playing: Boolean)
    /** Fade the music to this gain while another app speaks; 1 fades it back. */
    external fun duck(gain: Float)
    external fun stop()
    external fun finished(): String?

    const val DOWN = 0
    const val UP = 1
    const val DRAG = 2
    const val WHEEL_UP = 3
    const val WHEEL_DOWN = 4

    @Volatile
    private var initialized = false

    /** Paths as the desktop player expects them on Linux: ~ = shared storage, ~/Music the library. */
    @Synchronized
    fun ensureInit(ctx: Context) {
        if (initialized) return
        val home = Environment.getExternalStorageDirectory().absolutePath
        val config = ctx.filesDir.absolutePath
        val music = File(home, Environment.DIRECTORY_MUSIC).absolutePath
        init(ctx.applicationContext, home, config, music)
        initialized = true
    }

    data class Playing(val title: String, val artist: String, val playing: Boolean, val positionMs: Long, val durationMs: Long, val loading: Boolean)

    fun playing(): Playing? {
        val raw = nowPlaying() ?: return null
        val p = raw.split('\u0001')
        if (p.size < 6) return null
        return Playing(p[0], p[1], p[2] == "1", p[3].toLongOrNull() ?: 0, p[4].toLongOrNull() ?: 0, p[5] == "1")
    }
}
