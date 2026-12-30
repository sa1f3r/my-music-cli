package dev.sa1f3r.music

import android.annotation.SuppressLint
import android.graphics.Bitmap
import android.graphics.BitmapShader
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ComposeShader
import android.graphics.LinearGradient
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PorterDuff
import android.graphics.RadialGradient
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.RenderNode
import android.graphics.Shader
import android.graphics.Typeface
import android.os.Build
import androidx.annotation.RequiresApi
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.sin

/**
 * The pictures of assets/skin/stage.js drawn by Android itself: covers as a disc, a turning tile
 * or still, in ASCII, pixels or HD, and the visualizers. Units are those of the page.
 */
class StagePainter {
    /** How the theme draws, as in the "look" of the theme files. */
    class Look(
        val line: Int, val top: Int, val around: Int, val hub: Int,
        val bars: Int, val step: Float, val dots: Boolean, val colourful: Boolean, val tape: Boolean,
    )

    var look = Look(Color.WHITE, Color.WHITE, Color.WHITE, Color.WHITE, 28, 0f, dots = false, colourful = false, tape = false)
    var cover = 0
    var glyph = 2
    var visualizer = 0
    var artist = ""
    var album = ""
    var progress = 0f

    var angle = .3f
    var speed = 0f
    private val bands = FloatArray(32)

    /**
     * The last waveforms, the newest first, and when they came: old ones fade like the phosphor of
     * a tube (src/ui/scope.rs). A new one is taken thirty times a second, as in the terminal; more
     * often the line only shakes, while the fading itself is drawn with every frame.
     */
    private val scopes = Array(TRAIL) { FloatArray(256) }
    private val pairs = Array(TRAIL) { FloatArray(1024) }
    private val born = FloatArray(TRAIL) { -9f }
    private var clock = 0f

    private var tex = blank()
    /** The cover for the small pictures: shrunk evenly beforehand, or it would flicker. */
    private var mini = shrink(tex)
    private var range = 0f to 1f
    private var gradient = intArrayOf(Color.WHITE, Color.WHITE, Color.WHITE)
    private var edge = Color.GRAY
    private var front: Bitmap? = null
    private var spine: Bitmap? = null

    private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
    private val stroke = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE; strokeJoin = Paint.Join.ROUND }
    private val picture = Paint(Paint.FILTER_BITMAP_FLAG or Paint.ANTI_ALIAS_FLAG)
    /** Big pixels with hard edges. A new Paint smooths pictures by itself since Android 10. */
    private val blocks = Paint().apply { isFilterBitmap = false; isAntiAlias = false }
    private val signs = Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = Typeface.create(Typeface.MONOSPACE, Typeface.BOLD) }
    private val dots = Paint(Paint.FILTER_BITMAP_FLAG)
    private val path = Path()
    private val matrix = Matrix()
    private val rect = RectF()

    // ---- input ----

    /** 32 bands, 256 waveform points, 512 stereo pairs: one byte per character (src/skin.rs). */
    fun sound(data: String) {
        if (data.length < 1312) return
        for (i in 0 until 32) bands[i] = data[i].code / 255f
        if (clock - born[0] < .03f) return
        val scope = scopes[TRAIL - 1]
        val pair = pairs[TRAIL - 1]
        for (i in TRAIL - 1 downTo 1) {
            scopes[i] = scopes[i - 1]
            pairs[i] = pairs[i - 1]
            born[i] = born[i - 1]
        }
        scopes[0] = scope
        pairs[0] = pair
        born[0] = clock
        for (i in 0 until 256) scopes[0][i] = data[32 + i].code / 127.5f - 1
        for (i in 0 until 1024) pairs[0][i] = data[288 + i].code / 127.5f - 1
    }

    fun silence() = bands.fill(0f)

    /** Same speed and easing as the terminal player (src/core/art.rs). */
    fun turn(dt: Float, playing: Boolean) {
        clock += dt
        speed += ((if (playing) .95f else 0f) - speed) * (1 - exp(-dt / .32f))
        angle += speed * dt
    }

    fun moving() = abs(speed) > .002f || bands.any { it > .01f }

    fun load(cover: Bitmap?) {
        tex = cover?.let { Bitmap.createScaledBitmap(it, 640, 640, true).copy(Bitmap.Config.ARGB_8888, false) } ?: blank()
        tex.setHasMipMap(true)
        mini = shrink(tex)
        front = null
        measure()
    }

    fun named(artist: String, album: String) {
        if (artist == this.artist && album == this.album) return
        this.artist = artist
        this.album = album
        front = null
    }

    private fun blank() = Bitmap.createBitmap(640, 640, Bitmap.Config.ARGB_8888).also {
        val paint = Paint().apply { shader = LinearGradient(0f, 0f, 640f, 640f, 0xff3a5a68.toInt(), 0xff152a34.toInt(), Shader.TileMode.CLAMP) }
        Canvas(it).drawPaint(paint)
    }

    private fun shrink(from: Bitmap): Bitmap {
        var b = from
        for (side in intArrayOf(320, 160, 80)) b = Bitmap.createScaledBitmap(b, side, side, true)
        return b
    }

    /** Main colours and brightness range of the cover. */
    private fun measure() {
        val d = IntArray(24 * 24)
        Bitmap.createScaledBitmap(mini, 24, 24, true).getPixels(d, 0, 24, 0, 0, 24, 24)
        val hues = Array(12) { FloatArray(4) }
        val light = FloatArray(d.size)
        d.forEachIndexed { i, c ->
            val r = Color.red(c).toFloat()
            val g = Color.green(c).toFloat()
            val b = Color.blue(c).toFloat()
            val top = max(r, max(g, b))
            val e = top - min(r, min(g, b))
            light[i] = (r * .3f + g * .6f + b * .1f + top) / 510
            if (e >= 12) {
                val h = if (top == r) ((g - b) / e + 6) % 6 else if (top == g) (b - r) / e + 2 else (r - g) / e + 4
                hues[(h * 2).toInt() % 12].let { it[0] += e; it[1] += r * e; it[2] += g * e; it[3] += b * e }
            }
        }
        light.sort()
        range = light[23] to light[545]
        val best = hues.filter { it[0] > 60 }.sortedByDescending { it[0] }.take(2).map { floatArrayOf(it[1] / it[0], it[2] / it[0], it[3] / it[0]) }
        val main = best.getOrNull(0) ?: floatArrayOf(150f, 160f, 170f)
        val second = best.getOrNull(1) ?: main
        // Bright enough for a line on a dark screen, like the terminal's accents.
        fun lift(c: FloatArray): FloatArray {
            val k = max(1f, 215 / max(1f, c.max()))
            return FloatArray(3) { min(255f, c[it] * k + 25) }
        }
        fun color(c: FloatArray) = Color.rgb(c[0].toInt(), c[1].toInt(), c[2].toInt())
        val near = lift(main)
        gradient = intArrayOf(color(lift(second)), color(FloatArray(3) { near[it] * .4f + 150 }), color(near))
        edge = color(FloatArray(3) { 255 * min(1f, (main[it] / 255).pow(2.2f) * 1.25f + .2f).pow(.4545f) })
    }

    private fun band(i: Int) = bands[i and 31]
    /** How bright a waveform of the trail still is; [life] seconds bring it to a third. */
    private fun glow(lag: Int, life: Float) = if (lag == 0) 1f else .6f * exp(-(clock - born[lag]) / life)

    /** Pixels of the screen in one unit of the page. */
    var scale = 1f

    /**
     * The waveform of this moment over the fading ones before it. Signs and big pixels keep their own
     * light (see [trace]). Smooth lines are costly to draw, so each is drawn once, into a sheet of its
     * own, and afterwards the graphics chip only shows the sheet fainter and fainter.
     */
    private fun waves(q: Canvas, life: Float, draw: (Canvas, Int, Float) -> Unit) {
        if (glyph != 2) return draw(q, 0, 1f)
        if (Build.VERSION.SDK_INT < 29 || !q.isHardwareAccelerated) {
            for (lag in TRAIL - 1 downTo 0) glow(lag, life).let { if (it >= .05f) draw(q, lag, it) }
            return
        }
        sheets.show(q, life, draw)
    }

    private val sheets by lazy { makeSheets() }

    @SuppressLint("NewApi") // [waves] asks for the version first.
    private fun makeSheets() = Sheets()

    @RequiresApi(29)
    private inner class Sheets {
        private val nodes = Array(TRAIL) { RenderNode("wave").apply { setUseCompositingLayer(true, null) } }
        private val at = FloatArray(TRAIL) { -9f }
        private var kind = ""

        fun show(q: Canvas, life: Float, draw: (Canvas, Int, Float) -> Unit) {
            val w = (space.first * scale).toInt()
            val h = (space.second * scale).toInt()
            val now = "$visualizer $w $h ${look.line} ${look.around} $cover"
            if (kind != now) {
                kind = now
                at.fill(-9f)
            }
            // A returned surface may have dropped the sheets.
            val newest = at.indices.maxBy { at[it] }
            if (at[newest] < born[0] || !nodes[newest].hasDisplayList()) {
                val oldest = at.indices.minBy { at[it] }
                at[oldest] = born[0]
                val node = nodes[oldest]
                node.setPosition(0, 0, w, h)
                val c = node.beginRecording(w, h)
                c.scale(scale, scale)
                c.translate(offset.first, offset.second)
                draw(c, 0, 1f)
                node.endRecording()
            }
            q.save()
            q.translate(-offset.first, -offset.second)
            q.scale(1 / scale, 1 / scale)
            for (i in at.indices.sortedBy { at[it] }) {
                val light = if (at[i] == born[0]) 1f else .6f * exp(-(clock - at[i]) / life)
                if (light < .07f) {
                    // Its memory on the graphics chip goes with it.
                    nodes[i].discardDisplayList()
                    continue
                }
                if (!nodes[i].hasDisplayList()) continue
                nodes[i].alpha = light
                q.drawRenderNode(nodes[i])
            }
            q.restore()
        }
    }

    /** Size of the picture being drawn, and where its zero is now, for [Sheets]. */
    private var space = 1f to 1f
    private var offset = 0f to 0f

    private fun wave(p: Float, lag: Int = 0) = scopes[lag][(p * 255).roundToInt().coerceIn(0, 255)]

    private fun blend(p: Float): Int {
        val f = p.coerceIn(0f, .999f) * (gradient.size - 1)
        val i = f.toInt()
        val u = f - i
        fun mix(a: Int, b: Int) = (a + (b - a) * u).roundToInt()
        val a = gradient[i]
        val b = gradient[i + 1]
        return Color.rgb(mix(Color.red(a), Color.red(b)), mix(Color.green(a), Color.green(b)), mix(Color.blue(a), Color.blue(b)))
    }

    private fun ink(paint: Paint, color: Int, alpha: Float): Paint {
        paint.color = color
        paint.alpha = (Color.alpha(color) * alpha).roundToInt().coerceIn(0, 255)
        return paint
    }

    // ---- the cover with the visualizer around it ----

    fun drawStage(g: Canvas, w: Float, h: Float) {
        space = w to h
        offset = 0f to 0f
        val ring = visualizer == 3
        val rays = visualizer == 1
        val disc = cover == 0
        val tape = look.tape && cover == 2
        val a = min(w, h)
        val cx = w / 2
        val cy = h / 2
        val s = if (tape) {
            min(a * (if (ring) .66f else if (rays) .84f else 1.12f), w * (if (rays) .6f else .71f))
        } else {
            a * (if (ring) (if (disc) .8f else .62f) else if (rays) .76f else .95f)
        }
        if (ring || rays) {
            trace(g, stageLow, w, h, true) { q ->
                if (ring) ring(q, cx, cy, a, tape) else if (disc) rays(q, cx, cy, a, s) else frame(q, cx, cy, a, s, tape)
            }
        }
        cover(g, cx, cy, s)
    }

    private fun ring(q: Canvas, cx: Float, cy: Float, a: Float, wide: Boolean) {
        waves(q, .08f) { c, lag, light ->
            path.rewind()
            for (i in 0..240) {
                // Both halves mirror each other, so the loop has no seam.
                val p = i / 240f
                val r = a * (.445f + .05f * wave(if (p < .5f) p * 2 else 2 - p * 2, lag))
                val f = p * 2 * PI.toFloat() - PI.toFloat() / 2
                val x = cx + cos(f) * r * (if (wide) 1.42f else 1f)
                val y = cy + sin(f) * r
                if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
            }
            path.close()
            stroke.strokeWidth = if (lag > 0) 2f else 3f
            c.drawPath(path, ink(stroke, look.around, light))
        }
    }

    private fun rays(q: Canvas, cx: Float, cy: Float, a: Float, s: Float) {
        ink(fill, look.around, 1f)
        for (i in 0 until 64) {
            q.save()
            q.translate(cx, cy)
            q.rotate(i / 64f * 360 - 90)
            val x = s / 2 + a * .015f
            q.drawRect(x, -a * .0125f, x + a * (.012f + .095f * band(if (i < 32) i else 63 - i)), a * .0125f, fill)
            q.restore()
        }
    }

    private fun frame(q: Canvas, cx: Float, cy: Float, a: Float, s: Float, wide: Boolean) {
        ink(fill, look.around, 1f)
        val side = s * (if (cover == 1) 1f else .9f)
        for (k in 0 until 4) {
            val odd = k % 2 == 1
            val t = if (wide) (if (odd) s * .86f else s * 1.38f) else side
            val o = if (wide) (if (odd) s * 1.38f else s * .86f) else side
            var n = max(1, (t / (a * .045f)).roundToInt())
            var u = t / n
            if (glyph == 1) {
                // Whole pixels, so that the bars and the gaps between them are even.
                u = max(6f, (u / 3).roundToInt() * 3f)
                n = max(1, (t / u).toInt())
            }
            val start = if (glyph == 1) floor(-n * u / 6) * 3 else -t / 2 + u * .15f
            val thick = if (glyph == 1) u - 3 else u * .7f
            q.save()
            q.translate(cx, cy)
            q.rotate(k * 90f)
            for (i in 0 until n) {
                val l = a * (.012f + .1f * band((if (odd) n - 1 - i else i) * 32 / n))
                val x = start + i * u
                val y = -o / 2 - a * .025f
                q.drawRect(x, y - (if (glyph == 1) max(3f, l) else l), x + thick, y, fill)
            }
            q.restore()
        }
    }

    // ---- the visualizer under the cover ----

    fun drawStrip(g: Canvas, w: Float, h: Float) {
        space = w to h
        offset = if (visualizer == 4) w / 2 to h / 2 else 0f to 0f
        if (visualizer == 0 && glyph == 0) {
            barsOfText(g, w, h)
            return
        }
        trace(g, stripLow, w, h, look.colourful) { q ->
            when (visualizer) {
                0 -> bars(q, w, h)
                2 -> line(q, w, h)
                4 -> vector(q, w, h)
            }
        }
    }

    private fun bars(q: Canvas, w: Float, h: Float) {
        val n = look.bars
        val step = look.step
        val dotted = look.dots || glyph == 1
        val u = if (dotted) floor(w / n / 3) * 3 else w / n
        val left = floor((w - n * u) / 6) * 3
        val base = if (dotted) floor(h / 3) * 3 else h
        for (i in 0 until n) {
            val tall = (h - 6) * band(i * 32 / n)
            if (step > 0) {
                var y = 0
                while (y < max(1f, tall / step)) {
                    ink(fill, if (y * step > h * .62f) look.top else look.line, 1f)
                    val x = left + i * u + (if (dotted) 0f else 1f)
                    val t = base - (y + 1) * step + 1.5f
                    q.drawRect(x, t, x + u - (if (dotted) 3f else 2.5f), t + step - (if (dotted) 3f else 1.5f), fill)
                    y++
                }
            } else {
                val l = max(6f, tall)
                ink(fill, look.line, 1f)
                if (glyph == 1) {
                    val x = left + i * u
                    q.drawRect(x, floor((base - l) / 3) * 3, x + u - 3, base, fill)
                } else {
                    q.drawRoundRect(i * u + 2, h - l, i * u + u - 2, h, 6f, 6f, fill)
                }
            }
        }
    }

    private fun barsOfText(g: Canvas, w: Float, h: Float) {
        val fw = 7f
        val fh = 10f
        val n = (w / fw / 3).toInt()
        val rows = (h / fh).toInt()
        val left = (w - n * fw * 3 + fw) / 2
        write(11f, fw)
        signs.shader = null
        for (i in 0 until n) {
            val tall = max(.35f, band(i * 32 / n) * rows)
            signs.color = if (look.colourful) blend(i / n.toFloat()) else look.line
            var y = 0
            while (y < tall) {
                val c = GLYPHS[if (tall - y >= 1) min(9, 6 + y * 4 / rows) else 1 + ((tall - y) * 6).toInt()]
                g.drawText("$c$c", left + i * 3 * fw, h - (y + .5f) * fh + middle, signs)
                y++
            }
        }
    }

    private fun line(q: Canvas, w: Float, h: Float) {
        if (look.dots) {
            ink(fill, look.line, .6f)
            var x = 0f
            val y = floor(h / 6) * 3
            while (x < w) { q.drawRect(x, y, x + 3, y + 3, fill); x += 12 }
        } else {
            ink(fill, look.line, .22f)
            val cell = h / 4
            val thin = if (glyph == 1) 3f else 1f
            fun snap(v: Float) = if (glyph == 1) floor(v / 3) * 3 else v
            for (y in 0..4) snap(min(h - thin, y * cell)).let { q.drawRect(0f, it, w, it + thin, fill) }
            var x = w / 2 % cell
            while (x < w) { snap(x).let { q.drawRect(it, 0f, it + thin, h, fill) }; x += cell }
        }
        waves(q, .09f) { c, lag, light ->
            path.rewind()
            for (i in 0..200) {
                val x = i / 200f * w
                val y = h / 2 - (h / 2 - 3) * wave(i / 200f, lag)
                if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
            }
            stroke.strokeWidth = if (look.dots || glyph == 1) 3.5f else 2.5f
            c.drawPath(path, ink(stroke, look.line, light))
        }
    }

    private fun vector(q: Canvas, w: Float, h: Float) {
        val r = min(w, h) / 2 - 2
        q.save()
        q.translate(w / 2, h / 2)
        if (look.dots) {
            ink(fill, look.line, .35f)
            var d = -r
            while (d <= r) { q.drawRect(d, 0f, d + 3, 3f, fill); q.drawRect(0f, d, 3f, d + 3, fill); d += 12 }
        } else {
            stroke.strokeWidth = if (glyph == 1) 3f else 1f
            ink(stroke, look.line, if (glyph == 1) .24f else .35f)
            // On big pixels the frame runs through their middles.
            val e = if (glyph == 1) floor(r / 3) * 3 - 1.5f else r
            q.drawRect(-e, -e, e, e, stroke)
            for ((x, y) in AXES) q.drawLine(-x * e, -y * e, x * e, y * e, stroke)
        }
        if (glyph == 1) {
            // Lines this thick would fuse into a blot: every sample is a pixel of its own.
            val xy = pairs[0]
            ink(fill, look.line, 1f)
            for (i in 0 until 1024 step 4) {
                val x = floor((w / 2 + (xy[i + 1] - xy[i]) * .53f * r) / 3) * 3 - w / 2
                val y = floor((h / 2 - (xy[i] + xy[i + 1]) * .53f * r) / 3) * 3 - h / 2
                q.drawRect(x, y, x + 3, y + 3, fill)
            }
            q.restore()
            return
        }
        waves(q, .16f) { c, lag, light ->
            val xy = pairs[lag]
            path.rewind()
            // Mono is a vertical line, wide stereo spreads out (src/ui/scope.rs).
            for (i in 0 until 1024 step 4) {
                val x = (xy[i + 1] - xy[i]) * .53f * r
                val y = -(xy[i] + xy[i + 1]) * .53f * r
                if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
            }
            if (lag == 0) {
                stroke.strokeWidth = 5f
                c.drawPath(path, ink(stroke, look.line, .22f))
            }
            stroke.strokeWidth = if (lag == 0) 1.6f else 1.4f
            c.drawPath(path, ink(stroke, look.line, light))
        }
        q.restore()
    }

    /** A small picture put together in memory; two take turns, because the last one is still on its way to the screen. */
    private class Low {
        private val pair = arrayOfNulls<Bitmap>(2)
        private var turn = 0
        val canvas = Canvas()
        lateinit var bitmap: Bitmap
        var pixels = IntArray(0)

        /** Light of every sign or pixel, 0..1, left from the frames before. */
        var light = FloatArray(0)
        var kind = -1
        var at = 0f

        fun start(w: Int, h: Int) {
            turn = 1 - turn
            bitmap = pair[turn]?.takeIf { it.width == w && it.height == h } ?: Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888).also { pair[turn] = it }
            bitmap.eraseColor(0)
            canvas.setBitmap(bitmap)
            canvas.setMatrix(null)
            if (pixels.size != w * h) pixels = IntArray(w * h)
            if (light.size != w * h) light = FloatArray(w * h)
        }

        fun read() = bitmap.getPixels(pixels, 0, bitmap.width, 0, 0, bitmap.width, bitmap.height)
        fun write() = bitmap.setPixels(pixels, 0, bitmap.width, 0, 0, bitmap.width, bitmap.height)
    }

    private val stageLow = Low()
    private val stripLow = Low()
    private val coverLow = Low()

    private val dot = Bitmap.createBitmap(32, 32, Bitmap.Config.ARGB_8888).also {
        Canvas(it).drawCircle(16f, 16f, 1.35f / 3.4f * 32, Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE })
    }

    /** Draws a visualizer the way the cover is drawn: lit dots, big pixels or a smooth line. */
    private fun trace(g: Canvas, low: Low, w: Float, h: Float, coloured: Boolean, paint: (Canvas) -> Unit) {
        if (glyph == 2) {
            paint(g)
            return
        }
        val k = if (glyph == 0) 3.4f else 3f
        val cols = ceil(w / k).toInt()
        val rows = ceil(h / k).toInt()
        low.start(cols, rows)
        low.canvas.scale(1 / k, 1 / k)
        // Big pixels are lit whole or not at all: soft edges would turn into mud.
        fill.isAntiAlias = glyph != 1
        stroke.isAntiAlias = glyph != 1
        paint(low.canvas)
        fill.isAntiAlias = true
        stroke.isAntiAlias = true
        low.read()
        val d = low.pixels
        // Lines leave an afterglow, bars do not.
        val life = when (visualizer) { 2 -> .09f; 3 -> .08f; 4 -> .16f; else -> 0f }
        val kind = visualizer * 4 + glyph
        if (low.kind != kind) low.light.fill(0f)
        val fade = if (life > 0) exp(-(clock - low.at).coerceAtLeast(0f) / life) else 0f
        low.kind = kind
        low.at = clock
        val light = low.light
        for (i in d.indices) light[i] = max(light[i] * fade, min(1f, (d[i] ushr 24) / 170f))
        val own = (if (visualizer == 1 || visualizer == 3) look.around else look.line) and 0xffffff
        if (glyph == 1) {
            // Steps of light: a big pixel has no shades between them.
            for (i in d.indices) {
                val l = light[i]
                val a = if (l < .12f) 0 else if (l < .45f) 0x59 else if (l < .75f) 0x9e else 0xff
                d[i] = if (a == 0) 0 else (a shl 24) or (if (d[i] ushr 24 > 100) d[i] and 0xffffff else own)
            }
            low.write()
            rect.set(0f, 0f, cols * k, rows * k)
            g.drawBitmap(low.bitmap, null, rect, blocks)
            return
        }
        for (x in 0 until cols) {
            val column = if (coloured) blend(x / cols.toFloat()) and 0xffffff else 0
            var i = x
            while (i < d.size) {
                val l = light[i]
                val color = if (coloured) column else if (d[i] ushr 24 > 100) d[i] and 0xffffff else own
                d[i] = if (l < .1f) 0 else ((min(1f, l / .85f).pow(.8f) * 255).toInt() shl 24) or color
                i += cols
            }
        }
        low.write()
        // One sheet of colours seen through a sheet of round holes.
        val colours = BitmapShader(low.bitmap, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP)
        matrix.setScale(k, k)
        colours.setLocalMatrix(matrix)
        val holes = BitmapShader(dot, Shader.TileMode.REPEAT, Shader.TileMode.REPEAT)
        matrix.setScale(k / 32, k / 32)
        holes.setLocalMatrix(matrix)
        dots.shader = ComposeShader(colours, holes, PorterDuff.Mode.DST_IN)
        g.drawRect(0f, 0f, cols * k, rows * k, dots)
    }

    // ---- cover ----

    /** Distance from the middle of a sign to its baseline, for the size set by [write]. */
    private var middle = 0f

    private fun write(size: Float, advance: Float) {
        signs.textSize = size
        signs.textScaleX = 1f
        signs.textScaleX = advance / signs.measureText("0")
        middle = -(signs.ascent() + signs.descent()) / 2
    }

    private fun cover(g: Canvas, cx: Float, cy: Float, s: Float) {
        if (glyph == 2) {
            g.save()
            g.translate(cx, cy)
            paint(g, s, false)
            g.restore()
            return
        }
        val text = glyph == 0
        val small = s < 130
        val h = s * 1.06f
        val w = h * (if (look.tape && cover == 2) 1.36f else 1f)
        val cols = max(1, if (text) (w / (if (small) 3.4f else 5f)).toInt() else (w / (if (small) 2.5f else 5f)).roundToInt())
        val rows = max(1, if (text) (h / (if (small) 5.4f else 7.8f)).toInt() else (h / (if (small) 2.5f else 5f)).roundToInt())
        val low = coverLow
        low.start(cols, rows)
        low.canvas.translate(cols / 2f, rows / 2f)
        low.canvas.scale(cols / w, rows / h)
        paint(low.canvas, s, true)
        val left = cx - w / 2
        val top = cy - h / 2
        if (!text) {
            rect.set(left, top, left + w, top + h)
            g.drawBitmap(low.bitmap, null, rect, blocks)
            return
        }
        low.read()
        val d = low.pixels
        val dark = min(.3f, range.first * .62f)
        val span = max(dark + .25f, range.second * .96f) - dark
        val cw = w / cols
        val ch = h / rows
        val lines = CharArray(cols * rows)
        for (i in d.indices) {
            val c = d[i]
            if (c ushr 24 < 90) {
                lines[i] = ' '
                d[i] = 0
                continue
            }
            val r = c shr 16 and 255
            val gr = c shr 8 and 255
            val b = c and 255
            val l = ((r * .3f + gr * .6f + b * .1f + max(r, max(gr, b))) / 510 - dark) / span
            lines[i] = GLYPHS[(1 + l * 9.5f).toInt().coerceIn(1, 9)]
            d[i] = Color.rgb(min(255, r * 13 / 10 + 18), min(255, gr * 13 / 10 + 18), min(255, b * 13 / 10 + 18))
        }
        low.write()
        // Every row is written at once; its colours are the small picture itself, one pixel per sign.
        write(if (small) 5.8f else 8.4f, cw)
        signs.isFilterBitmap = false
        signs.shader = BitmapShader(low.bitmap, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP).apply {
            matrix.setScale(cw, ch)
            matrix.postTranslate(left, top)
            setLocalMatrix(matrix)
        }
        signs.color = Color.WHITE
        for (y in 0 until rows) g.drawText(lines, y * cols, cols, left, top + (y + .5f) * ch + middle, signs)
        signs.shader = null
    }

    private fun paint(g: Canvas, s: Float, low: Boolean) {
        val image = if (low) mini else tex
        when {
            cover == 0 -> disc(g, s / 2, image)
            cover == 1 && look.tape -> caseTurning(g, s, low)
            cover == 1 -> box(g, .94f, .94f, .085f, s / 2 / 1.31f, edge, { q, _ -> whole(q, image, 640f, 640f) }, null, 640f, 640f)
            look.tape -> cassette(g, s * 1.36f, image)
            else -> {
                val t = s * .88f
                val b = if (visualizer == 5) 0f else band(1)
                ink(fill, look.around, .1f + .12f * b)
                for (i in 3 downTo 1) {
                    val d = s * .02f * i * (.6f + b)
                    g.drawRect(-t / 2 - d, -t / 2 - d, t / 2 + d, t / 2 + d, fill)
                }
                rect.set(-t / 2, -t / 2, t / 2, t / 2)
                g.drawBitmap(image, null, rect, picture)
            }
        }
    }

    private fun whole(g: Canvas, image: Bitmap, w: Float, h: Float) {
        rect.set(0f, 0f, w, h)
        g.drawBitmap(image, null, rect, picture)
    }

    private fun disc(g: Canvas, r: Float, image: Bitmap) {
        g.drawCircle(0f, 0f, r, ink(fill, PLATE, 1f))
        fill.color = Color.WHITE
        fill.isFilterBitmap = true
        fill.shader = BitmapShader(image, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP).apply {
            matrix.setScale(2 * r / image.width, 2 * r / image.height)
            matrix.postTranslate(-r, -r)
            matrix.postRotate(Math.toDegrees(angle.toDouble()).toFloat())
            setLocalMatrix(matrix)
        }
        g.drawCircle(0f, 0f, r * .97f, fill)
        fill.shader = null
        if (r > 40) {
            stroke.strokeWidth = 1f
            stroke.color = 0x4708141a
            var x = .3f
            while (x < .96f) { g.drawCircle(0f, 0f, r * x, stroke); x += .085f }
            fill.color = 0x21ffffff
            rect.set(-r * .97f, -r * .97f, r * .97f, r * .97f)
            g.drawArc(rect, 28.6f, 19.5f, true, fill)
            g.drawArc(rect, 208.6f, 19.5f, true, fill)
        }
        g.drawCircle(0f, 0f, r * .075f, ink(fill, look.hub, 1f))
        g.drawCircle(0f, 0f, max(1f, r * .02f), ink(fill, PLATE, 1f))
    }

    private val from = FloatArray(8)
    private val to = FloatArray(8)

    /**
     * A box turning in front of a camera, as in src/core/art.rs (sample_spin_3d). [face] draws its
     * front (true) or back in a sheet of [w] by [h], [side] the edge in a sheet of 110 by [h].
     */
    private fun box(
        g: Canvas, hx: Float, hy: Float, hz: Float, k: Float, edge: Int,
        face: (Canvas, Boolean) -> Unit, side: ((Canvas) -> Unit)?, w: Float, h: Float,
    ) {
        val cam = 3.35f
        val c = cos(angle)
        val s = sin(angle)
        // Screen place of an upright edge: x and half its height.
        fun corner(lx: Float, lz: Float): Pair<Float, Float> {
            val z = cam / (cam + lx * s - lz * c)
            return (lx * c + lz * s) * z * k to hy * z * k
        }
        fun quad(a: Pair<Float, Float>, b: Pair<Float, Float>) {
            path.rewind()
            path.moveTo(a.first, -a.second)
            path.lineTo(b.first, -b.second)
            path.lineTo(b.first, b.second)
            path.lineTo(a.first, a.second)
            path.close()
        }
        // A flat sheet seen at an angle; `flip`: its right side is at a.
        fun lay(a: Pair<Float, Float>, b: Pair<Float, Float>, width: Float, flip: Boolean, draw: () -> Unit) {
            val u = if (flip) width else 0f
            val v = width - u
            floatArrayOf(u, 0f, v, 0f, v, h, u, h).copyInto(from)
            floatArrayOf(a.first, -a.second, b.first, -b.second, b.first, b.second, a.first, a.second).copyInto(to)
            val place = Matrix()
            if (!place.setPolyToPoly(from, 0, to, 0, 4)) return
            g.save()
            g.concat(place)
            draw()
            g.restore()
        }
        fun shade(a: Pair<Float, Float>, b: Pair<Float, Float>, alpha: Float) {
            quad(a, b)
            g.drawPath(path, ink(fill, 0xff040a0e.toInt(), alpha))
        }
        val turned = if (-cam * s > hx) 1 else if (-cam * s < -hx) -1 else 0
        if (turned != 0) {
            val a = corner(turned * hx, hz)
            val b = corner(turned * hx, -hz)
            quad(a, b)
            g.drawPath(path, ink(fill, edge, 1f))
            if (side != null) {
                lay(a, b, 110f, turned < 0) { side(g) }
                shade(a, b, .42f * (1 - abs(s)))
            }
        }
        val seen = if (cam * c > hz) 1 else if (cam * c < -hz) -1 else return
        val a = corner(-hx, seen * hz)
        val b = corner(hx, seen * hz)
        lay(a, b, w, seen < 0) { face(g, seen > 0) }
        val lit = if (seen > 0) .35f + .72f * abs(c) else (.28f + .58f * abs(c)) * .85f
        shade(a, b, 1 - min(1f, lit).pow(.4545f))
    }

    // ---- cassette deck ----

    private val source = Rect()

    private fun cassette(g: Canvas, w: Float, image: Bitmap) {
        fun plate(x: Float, y: Float, pw: Float, ph: Float, r: Float, color: Int) =
            g.drawRoundRect(x, y, x + pw, y + ph, r, r, ink(fill, color, 1f))
        fun dot(x: Float, y: Float, r: Float, color: Int) = g.drawCircle(x, y, r, ink(fill, color, 1f))
        g.save()
        g.scale(w / 350, w / 350)
        g.translate(-175f, -107f)
        plate(0f, 0f, 350f, 214f, 12f, 0xff30373a.toInt())
        plate(3f, 3f, 344f, 208f, 10f, 0xff1f2426.toInt())
        // The label: the middle band of the cover with round corners.
        val scale = image.width / 640f
        fill.color = Color.WHITE
        fill.isFilterBitmap = true
        fill.shader = BitmapShader(image, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP).apply {
            matrix.setScale(318 / (640 * scale), 154 / (310 * scale))
            matrix.postTranslate(16f, 12f - 200 * 154 / 310f)
            setLocalMatrix(matrix)
        }
        g.drawRoundRect(16f, 12f, 334f, 166f, 7f, 7f, fill)
        fill.shader = null
        plate(82f, 118f, 186f, 44f, 22f, 0xff11181a.toInt())
        plate(130f, 123f, 90f, 34f, 3f, 0xff4a3226.toInt())
        plate(130f, 123f, 22 + 18 * (1 - progress), 34f, 3f, 0xff2a1a12.toInt())
        for (x in floatArrayOf(106f, 244f)) {
            dot(x, 140f, 19f, PAPER)
            g.save()
            g.translate(x, 140f)
            g.scale(.78f, .78f)
            g.rotate(Math.toDegrees(angle * 1.6).toFloat())
            dot(0f, 0f, 18f, 0xff1b2022.toInt())
            ink(fill, PAPER, 1f)
            repeat(6) { g.rotate(60f); g.drawRect(-3f, -19f, 3f, -10f, fill) }
            dot(0f, 0f, 6f, PAPER)
            g.restore()
        }
        path.rewind()
        path.moveTo(70f, 212f)
        path.lineTo(82f, 174f)
        path.lineTo(268f, 174f)
        path.lineTo(280f, 212f)
        path.close()
        g.drawPath(path, ink(fill, 0xff3a4245.toInt(), 1f))
        dot(112f, 196f, 6f, 0xffd3d6d6.toInt())
        dot(238f, 196f, 6f, 0xffd3d6d6.toInt())
        g.restore()
    }

    /** The tape's case: cover card in front, title on the spine, the tape behind clear plastic. */
    private fun caseTurning(g: Canvas, s: Float, low: Boolean) {
        val k = s / 2 / 1.24f
        if (!low) {
            val w = k * (.35f + .78f * abs(cos(angle)))
            g.save()
            g.translate(0f, s * .475f)
            g.scale(1f, .1f)
            fill.color = Color.BLACK
            fill.shader = RadialGradient(0f, 0f, w, 0x8c000000.toInt(), 0, Shader.TileMode.CLAMP)
            g.drawCircle(0f, 0f, w, fill)
            fill.shader = null
            g.restore()
        }
        if (front == null) cards()
        val card = front ?: return
        val title = spine ?: return
        val small = if (low) shrinkOnce(card) else card
        box(g, .75f, .975f, .17f, k, PAPER, { q, ahead ->
            if (ahead) whole(q, small, 480f, 624f) else back(q, if (low) mini else tex)
        }, { q -> whole(q, title, 110f, 624f) }, 480f, 624f)
    }

    private var smallCard: Pair<Bitmap, Bitmap>? = null
    private fun shrinkOnce(card: Bitmap): Bitmap {
        smallCard?.let { if (it.first === card) return it.second }
        val half = Bitmap.createScaledBitmap(card, 240, 312, true)
        return Bitmap.createScaledBitmap(half, 120, 156, true).also { smallCard = card to it }
    }

    private fun back(g: Canvas, image: Bitmap) {
        g.drawRect(0f, 0f, 480f, 624f, ink(fill, 0xff7d8b92.toInt(), 1f))
        g.save()
        g.translate(240f, 312f)
        g.rotate(90f)
        cassette(g, 590f, image)
        g.restore()
        path.rewind()
        path.lineTo(300f, 0f)
        path.lineTo(0f, 390f)
        path.close()
        fill.color = 0x1fffffff
        g.drawPath(path, fill)
        rim(g, 480f, 624f)
    }

    private fun rim(g: Canvas, w: Float, h: Float) {
        stroke.strokeWidth = 8f
        stroke.color = 0x99ffffff.toInt()
        g.drawRect(4f, 4f, w - 4, h - 4, stroke)
    }

    private fun cards() {
        val text = Paint(Paint.ANTI_ALIAS_FLAG)
        val narrow = Typeface.create("sans-serif-condensed", Typeface.BOLD)
        fun say(g: Canvas, what: String, x: Float, y: Float, size: Float, face: Typeface, limit: Float) {
            text.color = 0xff1c1f20.toInt()
            text.typeface = face
            text.textSize = size
            text.textScaleX = 1f
            text.textScaleX = min(1f, limit / max(1f, text.measureText(what)))
            g.drawText(what, x, y, text)
        }
        front = Bitmap.createBitmap(480, 624, Bitmap.Config.ARGB_8888).also {
            val g = Canvas(it)
            g.drawColor(PAPER)
            rect.set(0f, 0f, 480f, 480f)
            g.drawBitmap(tex, null, rect, picture)
            g.drawRect(0f, 480f, 480f, 496f, ink(fill, ORANGE, 1f))
            say(g, artist, 22f, 550f, 52f, narrow, 380f)
            say(g, album, 22f, 596f, 34f, Typeface.create("sans-serif-condensed", Typeface.NORMAL), 380f)
            say(g, "A", 412f, 592f, 84f, narrow, 60f)
            fill.color = Color.WHITE
            fill.shader = LinearGradient(0f, 0f, 480f, 624f, intArrayOf(0x57ffffff, 0x0dffffff, 0x00ffffff, 0x00ffffff), floatArrayOf(0f, .3f, .301f, 1f), Shader.TileMode.CLAMP)
            g.drawRect(0f, 0f, 480f, 624f, fill)
            fill.shader = null
            rim(g, 480f, 624f)
            it.setHasMipMap(true)
        }
        spine = Bitmap.createBitmap(110, 624, Bitmap.Config.ARGB_8888).also {
            val g = Canvas(it)
            g.drawColor(PAPER)
            g.drawRect(0f, 0f, 110f, 58f, ink(fill, ORANGE, 1f))
            g.drawRect(0f, 600f, 110f, 624f, fill)
            g.translate(55f, 78f)
            g.rotate(90f)
            say(g, listOf(artist, album).filter(String::isNotEmpty).joinToString(" · "), 0f, 20f, 58f, narrow, 505f)
            it.setHasMipMap(true)
        }
    }

    // ---- the tonearm of the turntable lies over the record ----

    /** [colors]: shadow, arm, its light, the head. Units of the drawing in themes/turntable.html. */
    fun drawArm(g: Canvas, degrees: Float, colors: IntArray) {
        g.save()
        g.rotate(degrees, 56f, 38f)
        fun rod(x: Float) {
            path.rewind()
            path.moveTo(x, 0f)
            path.rLineTo(0f, 150f)
            path.rQuadTo(0f, 40f, -22f, 74f)
        }
        rod(56f)
        stroke.strokeWidth = 6f
        stroke.color = colors[0]
        g.save()
        g.translate(5f, 6f)
        g.drawPath(path, stroke)
        g.restore()
        stroke.color = colors[1]
        g.drawPath(path, stroke)
        rod(54f)
        stroke.strokeWidth = 1.5f
        stroke.color = colors[2]
        g.drawPath(path, stroke)
        ink(fill, colors[3], 1f)
        g.drawRoundRect(43f, -14f, 69f, 12f, 4f, 4f, fill)
        path.rewind()
        path.moveTo(38f, 210f)
        path.rLineTo(10f, 8f)
        path.rLineTo(-15f, 34f)
        path.rLineTo(-14f, -8f)
        path.close()
        g.drawPath(path, fill)
        g.restore()
    }

    private companion object {
        const val GLYPHS = " .:-=+*#%@"
        const val PLATE = 0xff0b1013.toInt()
        const val PAPER = 0xfff4f5f1.toInt()
        const val ORANGE = 0xffff5a1f.toInt()
        val AXES = listOf(1f to 1f, 1f to -1f, 0f to 1f, 1f to 0f)

        /** Waveforms kept for the afterglow: a third of a second. */
        const val TRAIL = 9
    }
}
