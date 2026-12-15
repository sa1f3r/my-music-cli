package dev.sa1f3r.music

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import androidx.core.app.NotificationCompat
import androidx.media.app.NotificationCompat.MediaStyle

/**
 * Keeps the player alive in the background and connects it to Android: media notification,
 * lock screen and headset buttons, audio focus and pausing when headphones are unplugged.
 *
 * Audio focus: a short sound (a voice message) makes the music quiet and then loud again; a
 * call pauses it; another app taking the sound for good (TikTok, a video) pauses it, and the
 * music comes back once that app is silent again.
 */
class PlayerService : Service() {
    private lateinit var session: MediaSessionCompat
    private lateinit var audio: AudioManager
    private val handler = Handler(Looper.getMainLooper())
    private var last: Native.Playing? = null
    private var focus: AudioFocusRequest? = null
    private var pausedByFocus = false
    private var ducked = false
    /** Paused because another app took the sound for good: resume once it is silent. */
    private var waitingSince = 0L
    private var silentPolls = 0

    private val noisy = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            Native.setPlaying(false)
        }
    }

    private val poll = object : Runnable {
        override fun run() {
            if (Native.finished() != null) {
                stopSelf()
                return
            }
            update(Native.playing())
            resumeWhenSilent()
            handler.postDelayed(this, 500)
        }
    }

    override fun onCreate() {
        super.onCreate()
        audio = getSystemService(AUDIO_SERVICE) as AudioManager
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, "Воспроизведение", NotificationManager.IMPORTANCE_LOW).apply {
                setShowBadge(false)
            },
        )
        session = MediaSessionCompat(this, "music").apply {
            setCallback(object : MediaSessionCompat.Callback() {
                override fun onPlay() = toggleIf(false)
                override fun onPause() = toggleIf(true)
                override fun onSkipToNext() = Native.key("n", 0)
                override fun onSkipToPrevious() = Native.key("p", 0)
                override fun onStop() = toggleIf(true)
            })
            setSessionActivity(openApp())
            isActive = true
        }
        registerReceiver(noisy, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
        startForeground(NOTIFICATION, notification(null), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        handler.post(poll)
    }

    private fun toggleIf(playing: Boolean) {
        if ((last?.playing == true) == playing) Native.setPlaying(!playing)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_PREV -> Native.key("p", 0)
            ACTION_TOGGLE -> Native.setPlaying(last?.playing != true)
            ACTION_NEXT -> Native.key("n", 0)
        }
        return START_STICKY
    }

    private fun resumeWhenSilent() {
        if (waitingSince == 0L) return
        if (System.currentTimeMillis() - waitingSince > 30 * 60 * 1000L) {
            waitingSince = 0L
            return
        }
        // The player's own stream stops while paused, so any music still heard is another app's.
        silentPolls = if (audio.isMusicActive) 0 else silentPolls + 1
        if (silentPolls >= 3) {
            waitingSince = 0L
            if (requestFocus()) Native.setPlaying(true)
        }
    }

    private fun update(now: Native.Playing?) {
        val prev = last
        last = now
        if (now?.playing == true && prev?.playing != true) {
            waitingSince = 0L
            requestFocus()
        }
        if (now == prev) return
        if (now != null && (prev == null || prev.title != now.title || prev.artist != now.artist || prev.durationMs != now.durationMs)) {
            session.setMetadata(
                MediaMetadataCompat.Builder()
                    .putString(MediaMetadataCompat.METADATA_KEY_TITLE, now.title)
                    .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, now.artist)
                    .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, now.durationMs)
                    .build(),
            )
        }
        session.setPlaybackState(
            PlaybackStateCompat.Builder()
                .setActions(
                    PlaybackStateCompat.ACTION_PLAY or PlaybackStateCompat.ACTION_PAUSE or
                        PlaybackStateCompat.ACTION_PLAY_PAUSE or PlaybackStateCompat.ACTION_SKIP_TO_NEXT or
                        PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS or PlaybackStateCompat.ACTION_STOP,
                )
                .setState(
                    if (now?.playing == true) PlaybackStateCompat.STATE_PLAYING else PlaybackStateCompat.STATE_PAUSED,
                    now?.positionMs ?: 0,
                    if (now?.playing == true) 1f else 0f,
                )
                .build(),
        )
        if (prev?.title != now?.title || prev?.artist != now?.artist || prev?.playing != now?.playing) {
            getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification(now))
        }
    }

    private fun requestFocus(): Boolean {
        val req = focus ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build(),
            )
            .setWillPauseWhenDucked(false)
            .setOnAudioFocusChangeListener { change -> onFocus(change) }
            .build()
        focus = req
        return audio.requestAudioFocus(req) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
    }

    private fun onFocus(change: Int) {
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT, AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                if (last?.playing != true) return
                if (audio.mode == AudioManager.MODE_NORMAL) {
                    // A voice message or a notification: keep playing, quietly.
                    ducked = true
                    Native.duck(true)
                } else {
                    // A call: pause, and play again when it ends.
                    pausedByFocus = true
                    Native.setPlaying(false)
                }
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                if (ducked) {
                    ducked = false
                    Native.duck(false)
                }
                if (last?.playing == true) {
                    Native.setPlaying(false)
                    waitingSince = System.currentTimeMillis()
                    silentPolls = 0
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                if (ducked) {
                    ducked = false
                    Native.duck(false)
                }
                if (pausedByFocus) Native.setPlaying(true)
                pausedByFocus = false
            }
        }
    }

    private fun openApp(): PendingIntent = PendingIntent.getActivity(
        this,
        0,
        Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun action(name: String, code: Int): PendingIntent = PendingIntent.getService(
        this,
        code,
        Intent(this, PlayerService::class.java).setAction(name),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun notification(now: Native.Playing?): Notification =
        NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(now?.title ?: "my music cli")
            .setContentText(now?.artist ?: "ничего не играет")
            .setContentIntent(openApp())
            .setOngoing(true)
            .setSilent(true)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .addAction(android.R.drawable.ic_media_previous, "Назад", action(ACTION_PREV, 1))
            .addAction(
                if (now?.playing == true) android.R.drawable.ic_media_pause else android.R.drawable.ic_media_play,
                if (now?.playing == true) "Пауза" else "Играть",
                action(ACTION_TOGGLE, 2),
            )
            .addAction(android.R.drawable.ic_media_next, "Дальше", action(ACTION_NEXT, 3))
            .setStyle(MediaStyle().setMediaSession(session.sessionToken).setShowActionsInCompactView(0, 1, 2))
            .build()

    override fun onTaskRemoved(rootIntent: Intent?) {
        // Swiping the app away from recent apps closes the player completely.
        Native.save()
        Native.stop()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        // Let the player write its settings, then end the process (and any yt-dlp it runs).
        Thread {
            Thread.sleep(700)
            android.os.Process.killProcess(android.os.Process.myPid())
        }.start()
    }

    override fun onDestroy() {
        handler.removeCallbacksAndMessages(null)
        runCatching { unregisterReceiver(noisy) }
        focus?.let { audio.abandonAudioFocusRequest(it) }
        session.release()
        Native.save()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    companion object {
        private const val CHANNEL = "playback"
        private const val NOTIFICATION = 1
        const val ACTION_PREV = "dev.sa1f3r.music.PREV"
        const val ACTION_TOGGLE = "dev.sa1f3r.music.TOGGLE"
        const val ACTION_NEXT = "dev.sa1f3r.music.NEXT"
    }
}
