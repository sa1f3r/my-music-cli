package dev.sa1f3r.music

import android.app.Activity
import android.app.ActivityManager
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationCompat
import java.io.File
import java.io.IOException
import java.lang.ref.WeakReference
import java.net.HttpURLConnection
import java.net.URL
import kotlin.concurrent.thread

/**
 * Updates the app from the repository's GitHub releases: asks for the latest one, downloads its
 * APK, checks it (package, version, signing key) and hands it to Android. It follows the public
 * "latest release" link, not api.github.com: the API allows 60 requests an hour per address,
 * and behind a VPN that address is shared with many people.
 *
 * Android decides how the install looks. The first time it asks the user to confirm; after that
 * Android 12+ lets an app update itself silently. Some phones (Xiaomi) refuse silent installs
 * after all: then the app asks for the usual confirmation and does so from then on. Installing
 * closes the app, so it never happens while music plays: a confirmation waits for a pause with
 * the app open, a silent install for the app to leave the screen.
 */
object Updater {
    private const val RELEASES = "https://github.com/sa1f3r/my-music-cli/releases"
    private const val APK = "my-music-cli-android-arm64.apk"
    private const val CHECK_EVERY_MS = 12 * 3600 * 1000L
    private const val TAG = "music"

    private class Release(val tag: String) {
        val version = tag.removePrefix("v")
        val url = "$RELEASES/download/$tag/$APK"
    }

    private val main = Handler(Looper.getMainLooper())
    private var screen = WeakReference<Activity>(null)

    /** Checking or downloading right now. */
    @Volatile
    private var busy = false

    /** Downloaded and checked, waiting to be installed. Main thread. */
    private var ready: File? = null
    private var readyVersion = ""
    private var installing = false

    /** Android showed the user a confirmation for the current install. */
    private var asked = false

    /** Android's confirmation that arrived while the app was off screen. */
    private var confirmation: Intent? = null

    // ---- when ----

    /** Once per launch: check if it is time, as soon as the player has read its settings. */
    fun start(context: Context) {
        val app = context.applicationContext
        status(app, "${current(app).versionName}")
        thread(name = "update-start", isDaemon = true) {
            var wait = 100
            while (Native.autoUpdate() < 0 && wait-- > 0) Thread.sleep(200)
            main.post {
                status(app, "${current(app).versionName}")
                check(app, manual = false)
            }
        }
    }

    fun onResume(activity: Activity) {
        screen = WeakReference(activity)
        if (installing && confirmation == null && activity.packageManager.packageInstaller.mySessions.none { it.isActive }) {
            // Android's window has gone without an answer.
            installing = false
        }
        if (confirmation != null) {
            if (Native.playing()?.playing != true) confirm(activity)
            return
        }
        // Give the player a moment: the user may be coming back to press play.
        main.postDelayed({ installIfQuiet() }, 1500)
    }

    fun onPause() {
        screen = WeakReference(null)
    }

    fun onStop(context: Context) {
        val app = context.applicationContext
        if (!canBeSilent(app)) return
        // Not when the player merely opened its own sign-in page or a system dialog is on top.
        main.postDelayed({ if (offScreen()) installIfQuiet(app) }, 5000)
    }

    private fun offScreen(): Boolean {
        val state = ActivityManager.RunningAppProcessInfo()
        ActivityManager.getMyMemoryState(state)
        return state.importance > ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
    }

    /** The row in the settings: install what is ready, or look for a new version now. */
    fun tapped(context: Context) {
        val file = ready
        if (confirmation != null) confirm(context) else if (file != null) install(context.applicationContext, file) else check(context, manual = true)
    }

    private fun confirm(context: Context) {
        val dialog = confirmation ?: return
        confirmation = null
        context.startActivity(dialog)
    }

    private fun installIfQuiet(background: Context? = null) {
        val activity = screen.get()
        val context = background ?: activity?.applicationContext ?: return
        val file = ready ?: return
        if (Native.autoUpdate() != 1 || Native.playing()?.playing == true) return
        // A silent install would close the app in front of the user: leave it for onStop.
        if (background == null && canBeSilent(context)) return
        // Refused once: do not ask again for this version, the settings row still installs it.
        if (prefs(context).getString("declined", null) == readyVersion) return
        install(context, file)
    }

    // ---- check and download ----

    fun check(context: Context, manual: Boolean) {
        val app = context.applicationContext
        if (busy || (!manual && Native.autoUpdate() != 1)) return
        val now = System.currentTimeMillis()
        val downloaded = dir(app).listFiles { f -> f.name.endsWith(".apk") }?.isNotEmpty() == true
        val due = now - prefs(app).getLong("checked", 0) !in 0 until CHECK_EVERY_MS
        if (!manual && !due && !downloaded) return
        busy = true
        thread(name = "update", isDaemon = true) {
            val mine = current(app)
            try {
                status(app, "${mine.versionName}, проверяю…")
                val release = latest()
                prefs(app).edit().putLong("checked", now).apply()
                if (!isNewer(release.version, mine.versionName.orEmpty())) {
                    dir(app).deleteRecursively()
                    status(app, "${mine.versionName}, последняя")
                } else {
                    fetch(app, mine, release, manual)
                }
            } catch (e: Exception) {
                Log.w(TAG, "update: $e")
                status(app, "${mine.versionName}, не получилось: ${reason(e)}")
            } finally {
                busy = false
            }
        }
    }

    private fun fetch(app: Context, mine: PackageInfo, release: Release, manual: Boolean) {
        val file = File(dir(app).apply { mkdirs() }, "${release.version}.apk")
        dir(app).listFiles()?.filter { it != file }?.forEach { it.delete() }
        if (!file.exists()) {
            val metered = app.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered
            if (metered && !manual) {
                // Not on the user's mobile data; look again at the next launch.
                prefs(app).edit().remove("checked").apply()
                status(app, "есть ${release.version}, скачаю по Wi-Fi (нажми, чтобы сейчас)")
                return
            }
            download(app, release, file)
        }
        verify(app, mine, file)
        main.post {
            ready = file
            readyVersion = release.version
            status(app, "${release.version} скачана, нажми, чтобы установить")
            if (manual) install(app, file) else installIfQuiet()
        }
    }

    /** releases/latest redirects to releases/tag/<tag>. */
    private fun latest(): Release {
        val connection = connect("$RELEASES/latest")
        connection.instanceFollowRedirects = false
        val target = connection.getHeaderField("Location").orEmpty()
        connection.disconnect()
        val tag = target.substringAfter("/releases/tag/", "")
        if (tag.isEmpty()) throw IOException("GitHub ответил ${connection.responseCode}")
        return Release(tag)
    }

    private fun download(app: Context, release: Release, file: File) {
        val connection = connect(release.url)
        when (val code = connection.responseCode) {
            200 -> {}
            404 -> throw IOException("в релизе ${release.version} пока нет APK")
            else -> throw IOException("GitHub ответил $code")
        }
        val size = connection.contentLengthLong
        val part = File(file.path + ".part")
        var done = 0L
        var shown = -1L
        connection.inputStream.use { input ->
            part.outputStream().use { output ->
                val buffer = ByteArray(64 * 1024)
                while (true) {
                    val n = input.read(buffer)
                    if (n < 0) break
                    output.write(buffer, 0, n)
                    done += n
                    val percent = if (size > 0) done * 100 / size else 0
                    if (percent != shown) {
                        shown = percent
                        status(app, "качаю ${release.version}: $percent%")
                    }
                }
            }
        }
        if ((size > 0 && done != size) || !part.renameTo(file)) {
            part.delete()
            throw IOException("файл скачался не до конца")
        }
    }

    private fun connect(url: String): HttpURLConnection {
        val connection = URL(url).openConnection() as HttpURLConnection
        connection.connectTimeout = 15_000
        connection.readTimeout = 30_000
        return connection
    }

    /** Android refuses a wrong APK too, but only after asking the user. */
    private fun verify(app: Context, mine: PackageInfo, file: File) {
        val info = app.packageManager.getPackageArchiveInfo(file.path, PackageManager.GET_SIGNING_CERTIFICATES)
        val problem = when {
            info == null -> "файл повреждён"
            info.packageName != app.packageName -> "это другое приложение"
            info.longVersionCode <= mine.longVersionCode -> "в релизе старая сборка"
            signers(info) != signers(mine) -> "другая подпись, поставь APK вручную"
            else -> return
        }
        file.delete()
        throw IOException(problem)
    }

    private fun signers(info: PackageInfo): Set<String> =
        info.signingInfo?.apkContentsSigners?.map { it.toCharsString() }?.toSet().orEmpty()

    /** "0.10.0" is newer than "0.9.2". */
    fun isNewer(candidate: String, installed: String): Boolean {
        val a = numbers(candidate)
        val b = numbers(installed)
        for (i in 0 until maxOf(a.size, b.size)) {
            val d = a.getOrElse(i) { 0 }.compareTo(b.getOrElse(i) { 0 })
            if (d != 0) return d > 0
        }
        return false
    }

    private fun numbers(version: String) =
        version.removePrefix("v").substringBefore('-').split('.').map { it.toIntOrNull() ?: 0 }

    // ---- install ----

    /** Android 12+ skips the confirmation when an app allowed to install updates itself. */
    private fun canBeSilent(context: Context): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
            !prefs(context).getBoolean("confirm", false) &&
            context.packageManager.canRequestPackageInstalls()

    private fun install(app: Context, file: File) {
        if (installing) return
        installing = true
        asked = false
        val silent = canBeSilent(app)
        status(app, "устанавливаю $readyVersion…")
        Native.save()
        thread(name = "update-install", isDaemon = true) {
            val installer = app.packageManager.packageInstaller
            var id = -1
            try {
                val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
                params.setAppPackageName(app.packageName)
                params.setSize(file.length())
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    params.setRequireUserAction(
                        if (silent) {
                            PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED
                        } else {
                            PackageInstaller.SessionParams.USER_ACTION_REQUIRED
                        },
                    )
                }
                id = installer.createSession(params)
                installer.openSession(id).use { session ->
                    session.openWrite("app", 0, file.length()).use { out ->
                        file.inputStream().use { it.copyTo(out) }
                        session.fsync(out)
                    }
                    val mutable = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
                    val done = PendingIntent.getBroadcast(
                        app, id, Intent(app, UpdateReceiver::class.java).setAction(UpdateReceiver.STATUS),
                        PendingIntent.FLAG_UPDATE_CURRENT or mutable,
                    )
                    session.commit(done.intentSender)
                }
            } catch (e: Exception) {
                Log.w(TAG, "update install: $e")
                if (id >= 0) runCatching { installer.abandonSession(id) }
                main.post { failed(app, reason(e), declined = false) }
            }
        }
    }

    /** Android's answer to the install, on the main thread. */
    fun installStatus(app: Context, intent: Intent) {
        when (val code = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                asked = true
                @Suppress("DEPRECATION")
                confirmation = intent.getParcelableExtra(Intent.EXTRA_INTENT)
                val activity = screen.get()
                if (activity != null) confirm(activity) else status(app, "$readyVersion ждёт подтверждения, нажми")
            }
            PackageInstaller.STATUS_SUCCESS -> installing = false
            else -> {
                Log.w(TAG, "update: status $code ${intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)}")
                val file = ready
                if (!asked && file != null && canBeSilent(app)) {
                    // The phone refuses silent installs: ask the user, now and later.
                    prefs(app).edit().putBoolean("confirm", true).apply()
                    installing = false
                    install(app, file)
                    return
                }
                val declined = asked && code == PackageInstaller.STATUS_FAILURE_ABORTED
                failed(app, if (declined) "отменено" else "Android отказал ($code)", declined)
            }
        }
    }

    private fun failed(app: Context, why: String, declined: Boolean) {
        installing = false
        confirmation = null
        if (declined) prefs(app).edit().putString("declined", readyVersion).apply()
        status(app, "$readyVersion: $why, нажми, чтобы повторить")
    }

    /** The new version is in place: clean up and offer to open it (the update closed the app). */
    fun updated(app: Context) {
        dir(app).deleteRecursively()
        prefs(app).edit().remove("declined").apply()
        val manager = app.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel("updates", "Обновления", NotificationManager.IMPORTANCE_LOW),
        )
        val open = PendingIntent.getActivity(
            app, 0, Intent(app, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val note = NotificationCompat.Builder(app, "updates")
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("Плеер обновлён до ${current(app).versionName}")
            .setContentText("Нажми, чтобы открыть")
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        // Without the notification permission Android just drops it.
        manager.notify(2, note)
    }

    // ---- small things ----

    private fun status(app: Context, text: String) {
        Log.i(TAG, "update: $text")
        Native.ensureInit(app)
        Native.updateStatus(text)
    }

    private fun reason(e: Exception) = when (e) {
        is java.net.UnknownHostException, is java.net.SocketTimeoutException, is java.net.ConnectException -> "нет связи с GitHub"
        else -> e.message ?: e.javaClass.simpleName
    }

    private fun current(app: Context): PackageInfo =
        app.packageManager.getPackageInfo(app.packageName, PackageManager.GET_SIGNING_CERTIFICATES)

    private fun dir(app: Context) = File(app.cacheDir, "update")

    private fun prefs(app: Context) = app.getSharedPreferences("update", Context.MODE_PRIVATE)
}

/** Install results and "the app was replaced by its new version". */
class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            STATUS -> Updater.installStatus(context.applicationContext, intent)
            Intent.ACTION_MY_PACKAGE_REPLACED -> Updater.updated(context.applicationContext)
        }
    }

    companion object {
        const val STATUS = "dev.sa1f3r.music.UPDATE_STATUS"
    }
}
