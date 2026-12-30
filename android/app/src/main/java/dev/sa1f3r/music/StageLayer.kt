package dev.sa1f3r.music

import android.content.Context
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.PorterDuff
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.PowerManager
import android.os.SystemClock
import android.view.Choreographer
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.widget.FrameLayout
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.Executors
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.max
import kotlin.math.min

/**
 * The moving pictures of the player, on surfaces of their own over the page. Every frame of a web
 * page passes through the whole browser; here the page stands still and only the picture is drawn,
 * so twice as many frames cost less. The page says what to draw and where ([show]) and keeps its
 * own drawing (stage.js) for screens that are on the move.
 */
class StageLayer(private val page: SkinView, private val frame: FrameLayout) {
    private val context: Context = page.context
    private val thread = HandlerThread("stage").apply { start() }
    private val handler = Handler(thread.looper)
    private val loader = Executors.newSingleThreadExecutor()
    private val stage = Pane()
    private val strip = Pane()

    /** Only the drawing thread touches these. */
    private val painter = StagePainter()
    private var scene: Scene? = null

    /** Read by the loader as well. */
    @Volatile
    private var song = ""
    private var ticking = false
    private var last = 0L
    private var fade = 1f
    private var look = ""
    private var announced = false

    /** Where the record stands, for the page to go on from. */
    @Volatile
    private var place = "0 0"

    private class Scene(o: JSONObject) {
        val stage: JSONArray = o.getJSONArray("stage")
        val strip: JSONArray? = o.optJSONArray("strip")
        val playing = o.getBoolean("playing")
        val arm: JSONArray? = o.optJSONArray("arm")
        val holes: JSONArray = o.getJSONArray("holes")
        val plate: JSONArray? = o.optJSONArray("plate")
        val listens = o.getInt("visualizer") != 5
    }

    /** One surface; its picture is [w] by [h] units of the page. */
    private inner class Pane : SurfaceHolder.Callback {
        val view = SurfaceView(context).apply {
            setZOrderOnTop(true)
            holder.setFormat(PixelFormat.TRANSLUCENT)
            holder.addCallback(this@Pane)
            visibility = View.GONE
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }

        @Volatile
        var ready = false
        var w = 1f
        var h = 1f

        override fun surfaceCreated(holder: SurfaceHolder) {
            // Lets the screen itself slow down to what is drawn.
            if (Build.VERSION.SDK_INT >= 30) runCatching { holder.surface.setFrameRate(rate().toFloat(), Surface.FRAME_RATE_COMPATIBILITY_DEFAULT) }
            ready = true
            handler.post { wake() }
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            handler.post { wake() }
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) {
            ready = false
            // Drawing must be over before the surface goes.
            synchronized(this) {}
        }

        /** Moves the surface over a canvas of the page: [x, y, width, height, inner width, inner height]. */
        fun put(at: JSONArray?, scale: Float) {
            if (at == null) {
                view.visibility = View.GONE
                return
            }
            fun px(i: Int) = (at.getDouble(i) * scale).toInt()
            val old = view.layoutParams as FrameLayout.LayoutParams
            if (old.leftMargin != px(0) || old.topMargin != px(1) || old.width != px(2) || old.height != px(3)) {
                view.layoutParams = FrameLayout.LayoutParams(px(2), px(3)).apply { leftMargin = px(0); topMargin = px(1) }
            }
            view.visibility = View.VISIBLE
        }

        fun paint(draw: (Canvas) -> Unit): Boolean = synchronized(this) {
            if (!ready) return false
            val canvas = runCatching { view.holder.lockHardwareCanvas() }.getOrNull() ?: return false
            try {
                canvas.drawColor(Color.TRANSPARENT, PorterDuff.Mode.CLEAR)
                canvas.scale(canvas.width / w, canvas.height / h)
                draw(canvas)
            } finally {
                runCatching { view.holder.unlockCanvasAndPost(canvas) }
            }
            true
        }
    }

    init {
        frame.addView(stage.view, FrameLayout.LayoutParams(1, 1))
        frame.addView(strip.view, FrameLayout.LayoutParams(1, 1))
    }

    /** Frames a second: the user's choice, half of it when the phone saves power. */
    private fun rate(): Int {
        val chosen = page.smoothness
        return if (context.getSystemService(PowerManager::class.java).isPowerSaveMode) min(30, chosen) else chosen
    }

    /** What to draw now, from the page; null: the page draws by itself again. */
    fun show(json: String?) {
        if (json == null) {
            handler.post { scene = null }
            // The page has just drawn its own picture underneath.
            frame.postDelayed({ if (wanted == null) { stage.put(null, 1f); strip.put(null, 1f) } }, 40)
            wanted = null
            return
        }
        wanted = json
        val o = JSONObject(json)
        val next = Scene(o)
        frame.post {
            if (wanted !== json) return@post
            val scale = page.width / o.getDouble("width").toFloat()
            stage.put(next.stage, scale)
            strip.put(next.strip, scale)
        }
        handler.post {
            if (scene == null) {
                painter.angle = o.getDouble("angle").toFloat()
                painter.speed = o.getDouble("speed").toFloat()
                announced = false
            }
            apply(next, o)
            wake()
        }
    }

    @Volatile
    private var wanted: String? = null

    fun place(): String = place

    fun close() {
        wanted = null
        handler.removeCallbacksAndMessages(null)
        handler.post {
            scene = null
            loader.shutdownNow()
            thread.quitSafely()
        }
    }

    private fun apply(next: Scene, o: JSONObject) {
        val l = o.getJSONObject("look")
        fun color(name: String) = runCatching { Color.parseColor(l.getString(name)) }.getOrDefault(Color.WHITE)
        painter.look = StagePainter.Look(
            color("v"), color("v2"), color("va"), color("hub"),
            l.optInt("bars", 28), l.optDouble("step", 0.0).toFloat(), l.optBoolean("dots"), l.optBoolean("colourful"), l.optBoolean("tape"),
        )
        painter.cover = o.getInt("cover")
        painter.glyph = o.getInt("glyph")
        painter.visualizer = o.getInt("visualizer")
        painter.progress = o.getDouble("progress").toFloat()
        painter.named(o.getString("artist"), o.getString("album"))
        if (!next.listens) painter.silence()
        val seen = "${painter.cover} ${painter.glyph} ${painter.visualizer} ${o.getString("song")}"
        if (scene != null && look != seen) fade = .1f
        look = seen
        if (song != o.getString("song") || scene == null && song.isEmpty()) {
            song = o.getString("song")
            val wantedSong = song
            runCatching { loader.execute { loadCover(wantedSong) } }
        }
        for ((pane, at) in listOf(stage to next.stage, strip to next.strip)) if (at != null) {
            pane.w = max(1f, at.getDouble(4).toFloat())
            pane.h = max(1f, at.getDouble(5).toFloat())
        }
        scene = next
    }

    /** From a file or the network, while the picture before goes on turning. */
    private fun loadCover(wanted: String) {
        // Skipped meanwhile: nobody will see it.
        if (song != wanted) return
        val bytes = if (wanted.isEmpty()) null else runCatching { Native.cover(wanted, 640) }.getOrNull()
        val cover = bytes?.let { BitmapFactory.decodeByteArray(it, 0, it.size) }
        handler.post {
            if (song == wanted) {
                painter.load(cover)
                fade = .1f
                wake()
            }
        }
    }

    private fun wake() {
        if (ticking || scene == null) return
        ticking = true
        last = 0
        Choreographer.getInstance().postFrameCallback(tick)
    }

    private val tick = object : Choreographer.FrameCallback {
        override fun doFrame(now: Long) {
            val scene = scene
            if (scene == null) {
                ticking = false
                return
            }
            val since = (now - last) / 1e9f
            // A 120 Hz screen calls twice as often as is needed for sixty frames.
            if (last != 0L && since < 1f / rate - .003f) {
                Choreographer.getInstance().postFrameCallback(this)
                return
            }
            if (SystemClock.uptimeMillis() - ratedAt > 2000) {
                rate = rate()
                ratedAt = SystemClock.uptimeMillis()
            }
            val dt = if (last == 0L) 0f else min(.1f, since)
            last = now
            painter.turn(dt, scene.playing)
            if (scene.listens) painter.sound(Native.skinSound())
            fade = min(1f, fade + dt / .3f)
            // The arm glides like the page's own one under it.
            scene.arm?.let { armTo = it.getDouble(2).toFloat() }
            armAt = if (last == 0L || !announced || abs(armTo - armAt) < .05f) armTo else armAt + (armTo - armAt) * (1 - exp(-dt / .13f))
            place = "${painter.angle} ${painter.speed}"
            val drawn = stage.paint { g ->
                painter.scale = g.width / stage.w
                drawStage(g, scene)
            }
            if (scene.strip != null) strip.paint { g ->
                painter.scale = g.width / strip.w
                faded(g, strip) { painter.drawStrip(g, strip.w, strip.h) }
            }
            if (drawn && !announced) {
                announced = true
                page.post { page.evaluateJavascript("App.taken()", null) }
            }
            // Without a surface (the app has left the screen) or movement nothing is drawn;
            // a new surface or a new scene starts it again.
            if (!stage.ready || drawn && !scene.playing && !painter.moving() && fade >= 1f && armAt == armTo) {
                ticking = false
                return
            }
            Choreographer.getInstance().postFrameCallback(this)
        }
    }

    private var rate = 60
    private var ratedAt = 0L
    private val holes = Path()
    private var armAt = 0f
    private var armTo = 0f

    private fun faded(g: Canvas, pane: Pane, draw: () -> Unit) {
        if (fade >= 1f) return draw()
        val save = g.saveLayerAlpha(0f, 0f, pane.w, pane.h, (fade * 255).toInt())
        draw()
        g.restoreToCount(save)
    }

    private fun drawStage(g: Canvas, scene: Scene) {
        // Round buttons in the corners stay above the picture.
        if (scene.holes.length() > 0 || scene.plate != null) {
            holes.rewind()
            scene.plate?.let {
                fun at(i: Int) = it.getDouble(i).toFloat()
                holes.addRoundRect(at(0), at(1), at(0) + at(2), at(1) + at(3), at(4), at(4), Path.Direction.CW)
            }
            for (i in 0 until scene.holes.length()) scene.holes.getJSONArray(i).let {
                holes.addCircle(it.getDouble(0).toFloat(), it.getDouble(1).toFloat(), it.getDouble(2).toFloat(), Path.Direction.CW)
            }
            g.clipOutPath(holes)
        }
        faded(g, stage) { painter.drawStage(g, stage.w, stage.h) }
        scene.arm?.let { arm ->
            g.save()
            g.translate(arm.getDouble(0).toFloat(), arm.getDouble(1).toFloat())
            painter.drawArm(g, armAt, IntArray(4) { runCatching { Color.parseColor(arm.getString(3 + it)) }.getOrDefault(Color.GRAY) })
            g.restore()
        }
    }
}
