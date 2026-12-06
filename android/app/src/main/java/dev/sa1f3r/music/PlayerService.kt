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
 * lock screen and headset buttons, audio focus (calls pause the music) and pausing when
 * headphones are unplugged. Commands go to the player as the same keys as on the PC.
 */
class PlayerService : Service() {
    private lateinit var session: MediaSessionCompat
    private lateinit var audio: AudioManager
    private val handler = Handler(Looper.getMainLooper())
    private var last: Native.Playing? = null
    private var focus: AudioFocusRequest? = null
    private var pausedByFocus = false

    private val noisy = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (last?.playing == true) Native.key(" ", 0)
        }
    }

    private val poll = object : Runnable {
        override fun run() {
            if (Native.finished() != null) {
                stopSelf()
                return
            }
            update(Native.playing())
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
        if ((last?.playing == true) == playing) Native.key(" ", 0)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_PREV -> Native.key("p", 0)
            ACTION_TOGGLE -> Native.key(" ", 0)
            ACTION_NEXT -> Native.key("n", 0)
        }
        return START_STICKY
    }

    private fun update(now: Native.Playing?) {
        val prev = last
        last = now
        if (now?.playing == true && prev?.playing != true) requestFocus()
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

    private fun requestFocus() {
        val req = focus ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build(),
            )
            .setOnAudioFocusChangeListener { change ->
                when (change) {
                    AudioManager.AUDIOFOCUS_LOSS, AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                        if (last?.playing == true) {
                            pausedByFocus = change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT
                            Native.key(" ", 0)
                        }
                    }
                    AudioManager.AUDIOFOCUS_GAIN -> {
                        if (pausedByFocus && last?.playing != true) Native.key(" ", 0)
                        pausedByFocus = false
                    }
                }
            }
            .build()
        focus = req
        audio.requestAudioFocus(req)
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
        // Swiping the app away keeps the music if it plays, like any player.
        if (last?.playing != true) {
            Native.save()
            stopSelf()
        }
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
