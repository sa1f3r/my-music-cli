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
import android.media.AudioPlaybackConfiguration
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.media.app.NotificationCompat.MediaStyle

/**
 * Keeps the player alive in the background and connects it to Android: media notification,
 * lock screen and headset buttons, audio focus and pausing when headphones are unplugged.
 *
 * Audio focus: a notification dips the music slightly, a voice message makes it quiet, both
 * with a smooth fade; a call or a video (TikTok, YouTube) fades it out and pauses it, and the
 * music comes back once that app lets the sound go.
 */
class PlayerService : Service() {
    private lateinit var session: MediaSessionCompat
    private lateinit var audio: AudioManager
    private val handler = Handler(Looper.getMainLooper())
    private var last: Native.Playing? = null
    private var focus: AudioFocusRequest? = null
    /** Paused for another app's temporary sound: resume when Android gives the focus back. */
    private var pausedByFocus = false
    /** Quietness asked by audio focus, and by a notification heard playing: the lower wins. */
    private var focusDuck = 1f
    private var soundDuck = 1f

    /** The position last given to the system, and when. */
    private var shownAt = 0L to 0L

    /**
     * Android skips the focus request for a notification while the music goes to a remote output
     * (scrcpy, casting), so notifications are also noticed by their sound.
     */
    private val sounds = object : AudioManager.AudioPlaybackCallback() {
        override fun onPlaybackConfigChanged(configs: MutableList<AudioPlaybackConfiguration>) {
            val heard = configs.any { it.audioAttributes.usage in NOTIFICATION_USAGES }
            val gain = if (heard) DUCK_NOTIFICATION else 1f
            if (gain == soundDuck) return
            Log.i("music", "notification sound: $heard")
            soundDuck = gain
            Native.duck(minOf(focusDuck, soundDuck))
        }
    }

    private fun duck(gain: Float) {
        focusDuck = gain
        Native.duck(minOf(focusDuck, soundDuck))
    }

    /** Fading out before a pause for another app. */
    private var fading = false
    private val pauseFaded = Runnable {
        fading = false
        Native.setPlaying(false)
    }
    private val resume = Runnable {
        if (pausedByFocus) {
            pausedByFocus = false
            Native.setPlaying(true)
        }
        duck(1f)
    }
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
            stayAwake()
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
                override fun onSkipToNext() = command("next")
                override fun onSkipToPrevious() = command("previous")
                override fun onSeekTo(pos: Long) = Native.skinCommand("""{"do":"seekShown","value":$pos}""")
                override fun onStop() = toggleIf(true)
            })
            setSessionActivity(openApp())
            isActive = true
        }
        publish(null)
        registerReceiver(noisy, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
        // The overload with a type came with Android 10.
        ServiceCompat.startForeground(this, NOTIFICATION, notification(null), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        audio.registerAudioPlaybackCallback(sounds, handler)
        handler.post(poll)
    }

    private fun toggleIf(playing: Boolean) {
        if (playing) Native.setPlaying(false) else command("play")
    }

    /** By name, not by key: keys belong to whatever window the player has open. */
    private fun command(name: String) = Native.skinCommand("{\"do\":\"$name\"}")

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_PREV -> command("previous")
            ACTION_TOGGLE -> toggleIf(last?.playing == true)
            ACTION_NEXT -> command("next")
        }
        // Without the player a revived service would be a notification with dead buttons.
        if (!Native.running()) stopSelf()
        return START_NOT_STICKY
    }

    private val awake by lazy {
        (getSystemService(POWER_SERVICE) as PowerManager).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "music:playing").apply { setReferenceCounted(false) }
    }
    private var heardAt = 0L

    /** The phone must not doze off between two tracks, while the next one is still being found. */
    private fun stayAwake() {
        val now = SystemClock.elapsedRealtime()
        if (last?.playing == true) {
            if (!awake.isHeld || now - heardAt > 60_000) awake.acquire(10 * 60_000L)
            heardAt = now
        } else if (awake.isHeld && now - heardAt > 60_000) {
            awake.release()
        }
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
            pausedByFocus = false
            duck(1f)
            if (!requestFocus()) {
                // A call is on: wait for its end if Android promises to tell.
                pausedByFocus = focusPromised
                Native.setPlaying(false)
            }
        }
        if (now == prev) return
        // The system counts the position itself while the music plays: tell it only about changes.
        val expected = shownAt.let { (position, at) -> if (now?.playing == true) position + SystemClock.elapsedRealtime() - at else position }
        val same = prev != null && now != null && prev.copy(positionMs = 0) == now.copy(positionMs = 0)
        if (same && kotlin.math.abs((now?.positionMs ?: 0) - expected) < 1500) return
        shownAt = (now?.positionMs ?: 0L) to SystemClock.elapsedRealtime()
        if (now != null && (prev == null || prev.title != now.title || prev.artist != now.artist || prev.durationMs != now.durationMs)) {
            session.setMetadata(
                MediaMetadataCompat.Builder()
                    .putString(MediaMetadataCompat.METADATA_KEY_TITLE, now.title)
                    .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, now.artist)
                    .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, now.durationMs)
                    .build(),
            )
        }
        publish(now)
        if (prev?.title != now?.title || prev?.artist != now?.artist || prev?.playing != now?.playing) {
            getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification(now))
        }
    }

    /** Without a state Android gives the session no buttons at all, not even «play». */
    private fun publish(now: Native.Playing?) {
        session.setPlaybackState(
            PlaybackStateCompat.Builder()
                .setActions(
                    PlaybackStateCompat.ACTION_PLAY or PlaybackStateCompat.ACTION_PAUSE or
                        PlaybackStateCompat.ACTION_PLAY_PAUSE or PlaybackStateCompat.ACTION_SKIP_TO_NEXT or
                        PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS or PlaybackStateCompat.ACTION_STOP or
                        PlaybackStateCompat.ACTION_SEEK_TO,
                )
                .setState(
                    if (now?.playing == true) PlaybackStateCompat.STATE_PLAYING else PlaybackStateCompat.STATE_PAUSED,
                    now?.positionMs ?: 0,
                    if (now?.playing == true) 1f else 0f,
                )
                .build(),
        )
    }

    private var focusPromised = false

    private fun requestFocus(): Boolean {
        val req = focus ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build(),
            )
            .setWillPauseWhenDucked(false)
            .setAcceptsDelayedFocusGain(true)
            .setOnAudioFocusChangeListener { change -> onFocus(change) }
            .build()
        focus = req
        val answer = audio.requestAudioFocus(req)
        focusPromised = answer == AudioManager.AUDIOFOCUS_REQUEST_DELAYED
        return answer == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
    }

    private fun onFocus(change: Int) {
        Log.i("music", "focus: $change, mode ${audio.mode}, others ${otherSounds()}")
        handler.removeCallbacks(resume)
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                if (last?.playing != true || fading) return
                duck(DUCK_NOTIFICATION)
                probe(ducking = true)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                // A track that is still loading must not start into a call.
                if (last?.loading == true) {
                    pausedByFocus = true
                    Native.setPlaying(false)
                }
                if (last?.playing != true || fading) return
                if (audio.mode != AudioManager.MODE_NORMAL) {
                    pausedByFocus = true
                    fadeOut()
                } else {
                    // TikTok and Telegram ask for the sound in the same way: get quiet at once,
                    // then see what they play.
                    duck(DUCK_VOICE)
                    probe(ducking = false)
                }
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                stopProbe()
                pausedByFocus = false
                if (last?.loading == true) Native.setPlaying(false)
                if (last?.playing == true) {
                    fadeOut()
                    waitingSince = System.currentTimeMillis()
                    silentPolls = 0
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                stopProbe()
                if (fading) {
                    handler.removeCallbacks(pauseFaded)
                    fading = false
                    pausedByFocus = false
                }
                // A paused player waits a moment: apps drop and retake the sound between videos.
                if (pausedByFocus) handler.postDelayed(resume, 600) else duck(1f)
            }
        }
    }

    private fun fadeOut() {
        fading = true
        duck(DUCK_VOICE)
        handler.postDelayed(pauseFaded, 450)
    }

    private var probing: Runnable? = null

    private fun stopProbe() {
        probing?.let { handler.removeCallbacks(it) }
        probing = null
    }

    /**
     * Finds out what the other app plays, which starts a moment after it takes the focus: a voice
     * message keeps the music quiet, anything else that did not agree to [ducking] pauses it.
     */
    private fun probe(ducking: Boolean) {
        stopProbe()
        var left = 12
        val check = object : Runnable {
            override fun run() {
                val sounds = otherSounds().filter { it.usage == AudioAttributes.USAGE_MEDIA }
                val voice = sounds.isNotEmpty() && sounds.all {
                    it.contentType == AudioAttributes.CONTENT_TYPE_MUSIC ||
                        it.contentType == AudioAttributes.CONTENT_TYPE_SPEECH
                }
                left--
                if (sounds.isEmpty() && left > 0) {
                    handler.postDelayed(this, 150)
                    return
                }
                probing = null
                Log.i("music", "focus: ${if (voice) "voice" else "other"}, ducking $ducking, $sounds")
                if (ducking) {
                    if (sounds.isNotEmpty()) duck(DUCK_VOICE)
                } else if (!voice) {
                    pausedByFocus = true
                    fadeOut()
                }
            }
        }
        probing = check
        handler.postDelayed(check, 150)
    }

    /**
     * What other apps play right now. Android hides whose sound it is, so drop one like ours:
     * the player's stream (cpal) has no content type set.
     */
    private fun otherSounds(): List<AudioAttributes> {
        val all = audio.activePlaybackConfigurations.map { it.audioAttributes }.toMutableList()
        if (last?.playing == true) {
            val own = all.indexOfFirst {
                it.usage == AudioAttributes.USAGE_MEDIA && it.contentType == AudioAttributes.CONTENT_TYPE_UNKNOWN
            }
            if (own >= 0) all.removeAt(own)
        }
        return all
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
        audio.unregisterAudioPlaybackCallback(sounds)
        focus?.let { audio.abandonAudioFocusRequest(it) }
        if (awake.isHeld) awake.release()
        session.release()
        Native.save()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    companion object {
        private const val CHANNEL = "playback"
        private const val NOTIFICATION = 1
        /** About -8 dB: the notification is heard, the music barely dips. */
        private const val DUCK_NOTIFICATION = 0.4f
        @Suppress("DEPRECATION")
        private val NOTIFICATION_USAGES = setOf(
            AudioAttributes.USAGE_NOTIFICATION,
            AudioAttributes.USAGE_NOTIFICATION_EVENT,
            AudioAttributes.USAGE_NOTIFICATION_COMMUNICATION_INSTANT,
            AudioAttributes.USAGE_NOTIFICATION_COMMUNICATION_DELAYED,
            AudioAttributes.USAGE_NOTIFICATION_COMMUNICATION_REQUEST,
        )
        /** About -18 dB: speech is clear over the music. */
        private const val DUCK_VOICE = 0.125f
        const val ACTION_PREV = "dev.sa1f3r.music.PREV"
        const val ACTION_TOGGLE = "dev.sa1f3r.music.TOGGLE"
        const val ACTION_NEXT = "dev.sa1f3r.music.NEXT"
    }
}
