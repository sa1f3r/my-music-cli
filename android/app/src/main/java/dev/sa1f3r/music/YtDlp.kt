package dev.sa1f3r.music

import android.content.Context
import android.util.Log
import com.yausername.youtubedl_android.YoutubeDL
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import kotlin.concurrent.thread

/**
 * yt-dlp for the phone (youtubedl-android: Python, the yt-dlp zipapp and QuickJS). The
 * player runs it itself (src/core/stream/youtube.rs); here it is only unpacked, kept up to
 * date (YouTube changes often) and handed over with the environment it needs.
 */
object YtDlp {
    @Volatile
    private var started = false

    /**
     * The last release whose YouTube challenge solver (ejs 0.8) runs on the QuickJS that
     * youtubedl-android ships. From 2026.12.06 on, yt-dlp bundles ejs 0.9, which that QuickJS
     * can't run: every track then fails with "needs a JS runtime". Newer releases are replaced
     * by this one until the library ships a newer QuickJS. Versions are YYYY.MM.DD[.build], so
     * plain string order is release order.
     */
    private const val FALLBACK = "2026.11.23"

    fun start(ctx: Context) {
        if (started) return
        started = true
        val app = ctx.applicationContext
        thread(name = "yt-dlp-setup", isDaemon = true) {
            try {
                YoutubeDL.init(app)
                handOver(app)
                val prefs = app.getSharedPreferences("yt-dlp", Context.MODE_PRIVATE)
                val now = System.currentTimeMillis()
                if (now - prefs.getLong("checked", 0) > 24 * 3600 * 1000L) {
                    val status = YoutubeDL.updateYoutubeDL(app, YoutubeDL.UpdateChannel.STABLE)
                    prefs.edit().putLong("checked", now).apply()
                    Log.i("music", "yt-dlp update: $status")
                    handOver(app)
                }
            } catch (e: Throwable) {
                Log.w("music", "yt-dlp: ${e.message}")
            }
        }
    }

    /** The same layout and environment youtubedl-android uses for its own runs. */
    private fun handOver(app: Context) {
        val base = File(app.noBackupFilesDir, "youtubedl-android")
        val packages = File(base, "packages")
        val python = File(packages, "python").absolutePath
        val bin = app.applicationInfo.nativeLibraryDir
        val libs = listOf("python", "ffmpeg", "aria2c")
            .joinToString(":") { File(packages, it).absolutePath + "/usr/lib" }
        val version = YoutubeDL.version(app)
        var script = File(base, "yt-dlp/yt-dlp")
        var release = version ?: "shipped"
        if (version != null && version > FALLBACK) {
            fallback(app)?.let {
                script = it
                release = FALLBACK
            }
        }
        val environment = arrayOf(
            "LD_LIBRARY_PATH=$libs",
            "SSL_CERT_FILE=$python/usr/etc/tls/cert.pem",
            "PATH=${System.getenv("PATH")}:$bin",
            "PYTHONHOME=$python/usr",
            "HOME=$python/usr",
            "TMPDIR=${app.cacheDir.absolutePath}",
        )
        script = unpacked(app, "$bin/libpython.so", script, release, environment) ?: script
        Log.i("music", "yt-dlp $version -> ${script.name}, ready: ${script.exists()}")
        Native.setYtDlp(
            arrayOf("$bin/libpython.so", script.absolutePath, "$bin/libqjs.so"),
            environment,
        )
    }

    /**
     * yt-dlp as a folder instead of a zip: Python can't keep compiled code for a zip and
     * compiles it again for every track, which is 1.5 of the 2 seconds yt-dlp takes to start.
     */
    private fun unpacked(
        app: Context, python: String, zip: File, release: String, environment: Array<String>,
    ): File? {
        val name = "yt-dlp-unpacked-$release-${zip.length()}"
        val dir = File(app.noBackupFilesDir, name)
        if (!File(dir, "__main__.py").exists()) {
            val part = File(app.noBackupFilesDir, "$name.part")
            part.deleteRecursively()
            val code = "import sys,zipfile;zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])"
            val run = ProcessBuilder(python, "-c", code, zip.absolutePath, part.absolutePath)
                .redirectErrorStream(true)
            environment.forEach { run.environment()[it.substringBefore('=')] = it.substringAfter('=') }
            val process = run.start()
            val output = process.inputStream.bufferedReader().readText()
            if (process.waitFor() != 0 || !part.renameTo(dir)) {
                Log.w("music", "yt-dlp unpacking: ${output.takeLast(300)}")
                part.deleteRecursively()
                return null
            }
            // Folders of earlier releases.
            app.noBackupFilesDir.listFiles()
                ?.filter { it.name.startsWith("yt-dlp-unpacked-") && it != dir }
                ?.forEach { it.deleteRecursively() }
        }
        return dir
    }

    /** The last good release, fetched once from yt-dlp's own GitHub releases. */
    private fun fallback(app: Context): File? {
        val file = File(app.noBackupFilesDir, "yt-dlp-$FALLBACK")
        if (file.length() > 1_000_000) return file
        return try {
            val url = URL("https://github.com/yt-dlp/yt-dlp/releases/download/$FALLBACK/yt-dlp")
            val connection = url.openConnection() as HttpURLConnection
            connection.instanceFollowRedirects = true
            connection.connectTimeout = 15_000
            connection.readTimeout = 60_000
            val part = File(file.path + ".part")
            connection.inputStream.use { input -> part.outputStream().use { input.copyTo(it) } }
            if (part.length() > 1_000_000 && part.renameTo(file)) file else null
        } catch (e: Throwable) {
            Log.w("music", "yt-dlp fallback: ${e.message}")
            null
        }
    }
}
