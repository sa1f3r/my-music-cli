package dev.sa1f3r.music

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface
import android.text.InputType
import android.util.SparseArray
import android.view.Choreographer
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.VelocityTracker
import android.view.View
import android.view.ViewConfiguration
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import java.nio.ByteBuffer

/**
 * Shows the player's screen exactly like a terminal does: a grid of monospace cells with
 * Campbell colours. Block elements, braille dots and box lines are drawn as shapes so they
 * join up seamlessly, the way a good terminal renders them.
 *
 * Taps become mouse clicks, vertical drags become the mouse wheel, horizontal drags become
 * mouse drags (seek bar, sliders), pinch changes the font size.
 */
class TerminalView(context: Context) : View(context) {
    private val prefs = context.getSharedPreferences("terminal", Context.MODE_PRIVATE)
    private var fontSp = prefs.getFloat(FONT_KEY, 13.5f)

    private val regular: Typeface = Fonts.regular(context)
    private val bold: Typeface = Fonts.bold(context)
    private val text = Paint(Paint.ANTI_ALIAS_FLAG or Paint.SUBPIXEL_TEXT_FLAG)
    private val fill = Paint()
    private val widths = SparseArray<Float>()
    private val glyph = CharArray(2)

    private var cellW = 1f
    private var cellH = 1f
    private var baseline = 0f
    private var cols = 0
    private var rows = 0

    private var fCols = 0
    private var fRows = 0
    private var chars = IntArray(0)
    private var fg = IntArray(0)
    private var bg = IntArray(0)
    private var flags = ByteArray(0)
    private var seq = -1L

    /** HD covers: placements of the current frame and their pixels by serial. */
    private data class Placement(val serial: Int, val x: Int, val y: Int, val w: Int, val h: Int)
    private val meta = IntArray(7 * 8)
    private var placements = emptyList<Placement>()
    private val bitmaps = object : LinkedHashMap<Int, Bitmap>(16, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<Int, Bitmap>): Boolean {
            val bytes = values.sumOf { it.byteCount.toLong() }
            if (bytes > 32L * 1024 * 1024 && size > 1) {
                eldest.value.recycle()
                return true
            }
            return false
        }
    }
    private val imagePaint = Paint(Paint.FILTER_BITMAP_FLAG)
    private val imageRect = RectF()
    private val small = Paint(Paint.ANTI_ALIAS_FLAG or Paint.SUBPIXEL_TEXT_FLAG)
    private var smallBaseline = 0f
    private val run = StringBuilder()

    private var keyboard = false

    var onFinished: (() -> Unit)? = null

    /** The player wants the on-screen keyboard (a text field got focus) or no longer does. */
    var onKeyboard: ((Boolean) -> Unit)? = null

    private val frameCallback = object : Choreographer.FrameCallback {
        override fun doFrame(frameTimeNanos: Long) {
            poll()
            if (isAttachedToWindow) Choreographer.getInstance().postFrameCallback(this)
        }
    }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        setBackgroundColor(BG or 0xFF000000.toInt())
        measureCells()
    }

    // ---- geometry ----

    private fun measureCells() {
        text.typeface = regular
        text.textSize = fontSp * resources.displayMetrics.scaledDensity
        cellW = text.measureText("M")
        val fm = text.fontMetrics
        cellH = ceil(fm.descent - fm.ascent)
        baseline = -fm.ascent
        small.typeface = regular
        small.textSize = text.textSize * 0.8f
        val sm = small.fontMetrics
        smallBaseline = (cellH - (sm.descent - sm.ascent)) / 2f - sm.ascent
        widths.clear()
    }

    private fun relayout() {
        if (width == 0 || height == 0) return
        val c = max(10, (width / cellW).toInt())
        val r = max(5, (height / cellH).toInt())
        if (c != cols || r != rows) {
            cols = c
            rows = r
            Native.start(cols, rows)
        }
        Native.cellSize(cellW.roundToInt(), cellH.roundToInt())
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        relayout()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        Choreographer.getInstance().postFrameCallback(frameCallback)
    }

    override fun onDetachedFromWindow() {
        Choreographer.getInstance().removeFrameCallback(frameCallback)
        super.onDetachedFromWindow()
    }

    private fun poll() {
        if (Native.finished() != null) {
            onFinished?.invoke()
            return
        }
        val size = Native.frameSize()
        if (size == 0) return
        val c = size ushr 16
        val r = size and 0xFFFF
        if (c * r != chars.size) {
            chars = IntArray(c * r)
            fg = IntArray(c * r)
            bg = IntArray(c * r)
            flags = ByteArray(c * r)
            seq = -1
        }
        fCols = c
        fRows = r
        val s = Native.frame(chars, fg, bg, flags, seq)
        if (s >= 0) {
            seq = s
            loadImages()
            when (Native.request()) {
                "sign-in" -> context.startActivity(android.content.Intent(context, LoginActivity::class.java))
                "update" -> Updater.tapped(context)
                "update-auto" -> Updater.check(context, manual = false)
            }
            val wants = Native.keyboard()
            if (wants != keyboard) {
                keyboard = wants
                if (wants) showKeyboard() else hideKeyboard()
                onKeyboard?.invoke(wants)
            }
            invalidate()
        }
    }

    private fun loadImages() {
        val count = Native.images(meta)
        val next = ArrayList<Placement>(count)
        for (n in 0 until count) {
            val o = n * 7
            val serial = meta[o]
            if (bitmaps[serial] == null) {
                val pixels = Native.imagePixels(serial) ?: continue
                val w = meta[o + 5]
                val h = meta[o + 6]
                if (w <= 0 || h <= 0 || pixels.size != w * h * 4) continue
                val bitmap = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
                bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(pixels))
                bitmaps[serial] = bitmap
            }
            next.add(Placement(serial, meta[o + 1], meta[o + 2], meta[o + 3], meta[o + 4]))
        }
        placements = next
    }

    // ---- drawing ----

    override fun onDraw(canvas: Canvas) {
        if (fCols == 0) return
        val ox = 0f
        val oy = 0f
        // Backgrounds first, merged into runs.
        for (y in 0 until fRows) {
            var x = 0
            while (x < fCols) {
                val color = bg[y * fCols + x]
                var end = x + 1
                while (end < fCols && bg[y * fCols + end] == color) end++
                if (color != BG) {
                    fill.color = color or 0xFF000000.toInt()
                    canvas.drawRect(ox + x * cellW, oy + y * cellH, ox + end * cellW, oy + (y + 1) * cellH, fill)
                }
                x = end
            }
        }
        for (p in placements) {
            val bitmap = bitmaps[p.serial] ?: continue
            imageRect.set(ox + p.x * cellW, oy + p.y * cellH, ox + (p.x + p.w) * cellW, oy + (p.y + p.h) * cellH)
            canvas.drawBitmap(bitmap, null, imageRect, imagePaint)
        }
        for (y in 0 until fRows) {
            val top = oy + y * cellH
            var x = 0
            while (x < fCols) {
                val i = y * fCols + x
                if (flags[i].toInt() and FLAG_SMALL != 0) {
                    x = drawSmall(canvas, y, x, ox, top)
                    continue
                }
                x++
                val cp = chars[i]
                if (cp == 0 || cp == ' '.code) {
                    if (flags[i].toInt() and 2 != 0) underline(canvas, ox + (x - 1) * cellW, top, fg[i])
                    continue
                }
                val left = ox + (x - 1) * cellW
                val color = fg[i] or 0xFF000000.toInt()
                if (!drawShape(canvas, cp, left, top, color, bg[i])) {
                    drawGlyph(canvas, cp, left, top, color, flags[i].toInt())
                }
                if (flags[i].toInt() and 2 != 0) underline(canvas, left, top, fg[i])
            }
        }
    }

    /**
     * Small text (artist, album, hints): a run of cells of one colour drawn as one line in a
     * smaller font, so it reads as proportional secondary text. Returns the column after it.
     */
    private fun drawSmall(canvas: Canvas, y: Int, start: Int, ox: Float, top: Float): Int {
        val base = y * fCols
        val color = fg[base + start]
        var end = start
        run.setLength(0)
        while (end < fCols && flags[base + end].toInt() and FLAG_SMALL != 0 && fg[base + end] == color) {
            val cp = chars[base + end]
            if (cp != 0) run.appendCodePoint(cp)
            end++
        }
        val textRun = run.trimEnd()
        if (textRun.isNotEmpty()) {
            small.color = color or 0xFF000000.toInt()
            canvas.drawText(textRun, 0, textRun.length, ox + start * cellW, top + smallBaseline, small)
        }
        return end
    }

    private fun underline(canvas: Canvas, left: Float, top: Float, color: Int) {
        fill.color = color or 0xFF000000.toInt()
        val t = max(1f, cellH / 16f)
        val y = top + baseline + t * 1.5f
        canvas.drawRect(left, y, left + cellW, y + t, fill)
    }

    private fun drawGlyph(canvas: Canvas, cp: Int, left: Float, top: Float, color: Int, f: Int) {
        val n = Character.toChars(cp, glyph, 0)
        text.typeface = if (f and 1 != 0) bold else regular
        text.color = color
        text.textSkewX = if (f and 4 != 0) -0.2f else 0f
        // Glyphs from fallback fonts (♪ ⤨ ① …) may be wider than a cell: squeeze them in.
        var w = widths[cp]
        if (w == null) {
            w = text.measureText(glyph, 0, n)
            widths.put(cp, w)
        }
        if (w > cellW * 1.05f) {
            text.textScaleX = cellW / w
            canvas.drawText(glyph, 0, n, left, top + baseline, text)
            text.textScaleX = 1f
        } else {
            canvas.drawText(glyph, 0, n, left + (cellW - w) / 2f, top + baseline, text)
        }
        if (f and 8 != 0) {
            fill.color = color
            canvas.drawRect(left, top + cellH / 2, left + cellW, top + cellH / 2 + max(1f, cellH / 16f), fill)
        }
    }

    /** Block elements, braille, box lines: drawn as exact shapes. */
    private fun drawShape(canvas: Canvas, cp: Int, l: Float, t: Float, color: Int, bgc: Int): Boolean {
        val r = l + cellW
        val b = t + cellH
        fill.color = color
        when (cp) {
            0x2580 -> canvas.drawRect(l, t, r, t + cellH / 2, fill) // ▀
            0x2584 -> canvas.drawRect(l, t + cellH / 2, r, b, fill) // ▄
            0x2588 -> canvas.drawRect(l, t, r, b, fill) // █
            in 0x2581..0x2587 -> canvas.drawRect(l, b - cellH * (cp - 0x2580) / 8f, r, b, fill) // ▁…▇
            in 0x2589..0x258F -> canvas.drawRect(l, t, l + cellW * (0x2590 - cp) / 8f, b, fill) // ▉…▏
            0x2590 -> canvas.drawRect(l + cellW / 2, t, r, b, fill) // ▐
            0x2594 -> canvas.drawRect(l, t, r, t + cellH / 8f, fill) // ▔
            0x2595 -> canvas.drawRect(r - cellW / 8f, t, r, b, fill) // ▕
            0x2591, 0x2592, 0x2593 -> { // ░▒▓
                fill.alpha = (cp - 0x2590) * 64
                canvas.drawRect(l, t, r, b, fill)
                fill.alpha = 255
            }
            0x25AA -> { // ▪
                val s = min(cellW, cellH) * 0.42f
                canvas.drawRect(l + (cellW - s) / 2, t + (cellH - s) / 2, l + (cellW + s) / 2, t + (cellH + s) / 2, fill)
            }
            in 0x2800..0x28FF -> braille(canvas, cp - 0x2800, l, t)
            else -> return box(canvas, cp, l, t)
        }
        return true
    }

    private fun braille(canvas: Canvas, bits: Int, l: Float, t: Float) {
        if (bits == 0) return
        val rad = min(cellW / 4f, cellH / 8f) * 0.72f
        for (dot in 0 until 8) {
            if (bits and (1 shl dot) == 0) continue
            val (col, row) = BRAILLE[dot]
            canvas.drawCircle(l + cellW * (col * 2 + 1) / 4f, t + cellH * (row * 2 + 1) / 8f, rad, fill)
        }
    }

    /** Light/heavy lines and corners: up, right, down, left weights (0 none, 1 light, 2 heavy). */
    private fun box(canvas: Canvas, cp: Int, l: Float, t: Float): Boolean {
        val spec = BOX[cp] ?: return false
        val cx = l + cellW / 2
        val cy = t + cellH / 2
        val thin = max(1f, (cellH / 18f).roundToInt().toFloat())
        fun w(k: Int) = if (k == 2) thin * 2.2f else thin
        val (up, right, down, left) = spec
        if (left > 0) canvas.drawRect(l, cy - w(left) / 2, cx + w(left) / 2, cy + w(left) / 2, fill)
        if (right > 0) canvas.drawRect(cx - w(right) / 2, cy - w(right) / 2, l + cellW, cy + w(right) / 2, fill)
        if (up > 0) canvas.drawRect(cx - w(up) / 2, t, cx + w(up) / 2, cy + w(up) / 2, fill)
        if (down > 0) canvas.drawRect(cx - w(down) / 2, cy - w(down) / 2, cx + w(down) / 2, t + cellH, fill)
        return true
    }

    // ---- touch ----

    private val slop = ViewConfiguration.get(context).scaledTouchSlop
    private var downX = 0f
    private var downY = 0f
    private var lastY = 0f
    private var mode = 0 // 0 tap, 1 wheel, 2 drag, 3 pinch
    private var lastDragCell = -1
    private var velocity: VelocityTracker? = null
    private var flingSteps = 0f
    private var flingCell = 0 to 0

    private val scale = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScale(detector: ScaleGestureDetector): Boolean {
            mode = 3
            val next = (fontSp * detector.scaleFactor).coerceIn(6f, 24f)
            if (abs(next - fontSp) > 0.05f) {
                fontSp = next
                measureCells()
                relayout()
                invalidate()
            }
            return true
        }

        override fun onScaleEnd(detector: ScaleGestureDetector) {
            prefs.edit().putFloat(FONT_KEY, fontSp).apply()
        }
    })

    private fun col(x: Float) = (x / cellW).toInt().coerceIn(0, max(0, fCols - 1))
    private fun row(y: Float) = (y / cellH).toInt().coerceIn(0, max(0, fRows - 1))

    private val flinger = object : Runnable {
        override fun run() {
            if (abs(flingSteps) < 0.5f) return
            val dir = if (flingSteps < 0) Native.WHEEL_DOWN else Native.WHEEL_UP
            Native.touch(dir, flingCell.first, flingCell.second)
            flingSteps *= 0.86f
            postDelayed(this, 16)
        }
    }

    override fun onTouchEvent(e: MotionEvent): Boolean {
        scale.onTouchEvent(e)
        if (velocity == null) velocity = VelocityTracker.obtain()
        velocity?.addMovement(e)
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                removeCallbacks(flinger)
                flingSteps = 0f
                downX = e.x
                downY = e.y
                lastY = e.y
                mode = 0
                lastDragCell = -1
                requestFocus()
            }
            MotionEvent.ACTION_POINTER_DOWN -> mode = 3
            MotionEvent.ACTION_MOVE -> {
                if (mode == 3) return true
                val dx = e.x - downX
                val dy = e.y - downY
                if (mode == 0 && hypot(dx, dy) > slop) {
                    if (abs(dx) > abs(dy)) {
                        mode = 2
                        Native.touch(Native.DOWN, col(downX), row(downY))
                    } else {
                        mode = 1
                    }
                }
                if (mode == 1) {
                    val steps = ((e.y - lastY) / cellH).toInt()
                    if (steps != 0) {
                        val dir = if (steps < 0) Native.WHEEL_DOWN else Native.WHEEL_UP
                        repeat(abs(steps)) { Native.touch(dir, col(downX), row(e.y)) }
                        lastY += steps * cellH
                    }
                } else if (mode == 2) {
                    val cell = row(e.y) * 10000 + col(e.x)
                    if (cell != lastDragCell) {
                        lastDragCell = cell
                        Native.touch(Native.DRAG, col(e.x), row(e.y))
                    }
                }
            }
            MotionEvent.ACTION_UP -> {
                when (mode) {
                    0 -> {
                        Native.touch(Native.DOWN, col(e.x), row(e.y))
                        Native.touch(Native.UP, col(e.x), row(e.y))
                    }
                    1 -> {
                        velocity?.computeCurrentVelocity(1000)
                        val vy = velocity?.yVelocity ?: 0f
                        if (abs(vy) > 1200) {
                            flingSteps = vy / cellH / 60f
                            flingCell = col(downX) to row(e.y)
                            post(flinger)
                        }
                    }
                    2 -> Native.touch(Native.UP, col(e.x), row(e.y))
                }
                velocity?.recycle()
                velocity = null
            }
            MotionEvent.ACTION_CANCEL -> {
                if (mode == 2) Native.touch(Native.UP, col(e.x), row(e.y))
                velocity?.recycle()
                velocity = null
            }
        }
        return true
    }

    // ---- keyboard ----

    fun showKeyboard() {
        requestFocus()
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        imm.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
    }

    fun hideKeyboard() {
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        imm.hideSoftInputFromWindow(windowToken, 0)
    }

    fun toggleKeyboard() {
        requestFocus()
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        @Suppress("DEPRECATION")
        imm.toggleSoftInput(InputMethodManager.SHOW_IMPLICIT, 0)
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        // Like Termux: a "visible password" field gets plain characters without autocorrect.
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or
            InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
            InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
        return object : BaseInputConnection(this, false) {
            override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
                sendText(text)
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                repeat(max(1, beforeLength)) { Native.key("backspace", 0) }
                return true
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                if (event.action == KeyEvent.ACTION_DOWN) handleKey(event)
                return true
            }
        }
    }

    private fun sendText(text: CharSequence) {
        var i = 0
        while (i < text.length) {
            val cp = Character.codePointAt(text, i)
            i += Character.charCount(cp)
            when (cp) {
                '\n'.code -> Native.key("enter", 0)
                else -> Native.key(String(Character.toChars(cp)), 0)
            }
        }
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (keyCode == KeyEvent.KEYCODE_VOLUME_UP || keyCode == KeyEvent.KEYCODE_VOLUME_DOWN ||
            keyCode == KeyEvent.KEYCODE_BACK
        ) {
            return super.onKeyDown(keyCode, event)
        }
        return handleKey(event)
    }

    private fun handleKey(event: KeyEvent): Boolean {
        var mods = 0
        if (event.isShiftPressed) mods = mods or 1
        if (event.isCtrlPressed) mods = mods or 2
        if (event.isAltPressed) mods = mods or 4
        val name = when (event.keyCode) {
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> "enter"
            KeyEvent.KEYCODE_DEL -> "backspace"
            KeyEvent.KEYCODE_FORWARD_DEL -> "delete"
            KeyEvent.KEYCODE_ESCAPE -> "esc"
            KeyEvent.KEYCODE_TAB -> if (event.isShiftPressed) "backtab" else "tab"
            KeyEvent.KEYCODE_DPAD_LEFT -> "left"
            KeyEvent.KEYCODE_DPAD_RIGHT -> "right"
            KeyEvent.KEYCODE_DPAD_UP -> "up"
            KeyEvent.KEYCODE_DPAD_DOWN -> "down"
            KeyEvent.KEYCODE_MOVE_HOME -> "home"
            KeyEvent.KEYCODE_MOVE_END -> "end"
            KeyEvent.KEYCODE_PAGE_UP -> "pageup"
            KeyEvent.KEYCODE_PAGE_DOWN -> "pagedown"
            in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> "f${event.keyCode - KeyEvent.KEYCODE_F1 + 1}"
            else -> {
                val ch = event.getUnicodeChar(event.metaState and KeyEvent.META_CTRL_MASK.inv())
                if (ch == 0) return false
                // Shift is already in the character itself.
                mods = mods and 1.inv()
                String(Character.toChars(ch))
            }
        }
        Native.key(name, mods)
        return true
    }

    companion object {
        const val BG = 0x0C0C0C
        private const val FLAG_SMALL = 16

        // A new key so the larger default replaces sizes saved for the old layout.
        private const val FONT_KEY = "font_sp_v2"

        /** Braille dot n → (column, row). */
        private val BRAILLE = arrayOf(0 to 0, 0 to 1, 0 to 2, 1 to 0, 1 to 1, 1 to 2, 0 to 3, 1 to 3)

        private data class Box(val up: Int, val right: Int, val down: Int, val left: Int)

        private val BOX = HashMap<Int, Box>().apply {
            put(0x2500, Box(0, 1, 0, 1)) // ─
            put(0x2501, Box(0, 2, 0, 2)) // ━
            put(0x2502, Box(1, 0, 1, 0)) // │
            put(0x2503, Box(2, 0, 2, 0)) // ┃
            put(0x250C, Box(0, 1, 1, 0)) // ┌
            put(0x2510, Box(0, 0, 1, 1)) // ┐
            put(0x2514, Box(1, 1, 0, 0)) // └
            put(0x2518, Box(1, 0, 0, 1)) // ┘
            put(0x251C, Box(1, 1, 1, 0)) // ├
            put(0x2524, Box(1, 0, 1, 1)) // ┤
            put(0x252C, Box(0, 1, 1, 1)) // ┬
            put(0x2534, Box(1, 1, 0, 1)) // ┴
            put(0x253C, Box(1, 1, 1, 1)) // ┼
            put(0x256D, Box(0, 1, 1, 0)) // ╭
            put(0x256E, Box(0, 0, 1, 1)) // ╮
            put(0x256F, Box(1, 0, 0, 1)) // ╯
            put(0x2570, Box(1, 1, 0, 0)) // ╰
            put(0x250F, Box(0, 2, 2, 0)) // ┏
            put(0x2513, Box(0, 0, 2, 2)) // ┓
            put(0x2517, Box(2, 2, 0, 0)) // ┗
            put(0x251B, Box(2, 0, 0, 2)) // ┛
        }
    }
}
