package com.pastelwave.app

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
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.drawable.Icon
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.Uri
import android.os.Binder
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.provider.OpenableColumns
import android.util.Log
import android.webkit.MimeTypeMap
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

data class TrackItem(val id: String, val title: String, val uri: String)
data class PlaylistInfo(val id: String, val name: String, val count: Int)

/**
 * 再生の本体。Activity が閉じても動き続ける Foreground Service。
 * 音声処理はすべて Rust（Native）。ここは Android API との橋渡しだけ。
 * Kotlin 側の状態（tracks など）はメインスレッドでのみ触る。
 */
class PlayerService : Service() {

    fun interface Listener {
        fun onPlayerChanged()
    }

    inner class LocalBinder : Binder() {
        val service: PlayerService get() = this@PlayerService
    }

    companion object {
        private const val TAG = "PastelWave"
        const val ACTION_PLAY = "com.pastelwave.app.PLAY"
        const val ACTION_PAUSE = "com.pastelwave.app.PAUSE"
        const val ACTION_NEXT = "com.pastelwave.app.NEXT"
        const val ACTION_PREV = "com.pastelwave.app.PREV"
        const val ACTION_STOP = "com.pastelwave.app.STOP"
        private const val CHANNEL_ID = "playback"
        private const val NOTIF_ID = 1
        private const val PREFS = "pastelwave"
        private const val KEY_PLAYLIST = "playlist"
        private const val PASTEL_BG = 0xFF8AB6F9.toInt()
    }

    private val binder = LocalBinder()
    private val main = Handler(Looper.getMainLooper())
    private val listeners = CopyOnWriteArraySet<Listener>()

    @Volatile private var handle = 0L
    @Volatile private var outputLatencyFrames = 0

    private lateinit var session: MediaSession
    private lateinit var audioManager: AudioManager
    private lateinit var notificationManager: NotificationManager
    private lateinit var focusRequest: AudioFocusRequest
    private lateinit var wakeLock: PowerManager.WakeLock
    private lateinit var renderThread: RenderThread
    private lateinit var artwork: Bitmap

    private var resumeOnFocusGain = false
    private var noisyRegistered = false
    private var isForeground = false
    private var hasPlayed = false
    private var lastMetaKey: String? = null

    var tracks: List<TrackItem> = emptyList()
        private set
    var currentIndex = -1
        private set
    var playlists: List<PlaylistInfo> = emptyList()
        private set
    var activePlaylist = 0
        private set

    // ------------------------------------------------------------ ライフサイクル

    override fun onCreate() {
        super.onCreate()
        handle = Native.create()
        getSharedPreferences(PREFS, MODE_PRIVATE).getString(KEY_PLAYLIST, null)?.let {
            Native.libraryRestore(handle, it) // 旧版（1 プレイリスト）の保存データも自動で移行
        }
        syncPlaylist()

        audioManager = getSystemService(AudioManager::class.java)
        notificationManager = getSystemService(NotificationManager::class.java)
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        focusRequest = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attrs)
            .setWillPauseWhenDucked(false) // 通知音などはシステムが自動で音量を下げる
            .setOnAudioFocusChangeListener(::onFocusChange, main)
            .build()
        wakeLock = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "PastelWave:playback")
            .apply { setReferenceCounted(false) }
        artwork = makeArtwork()

        notificationManager.createNotificationChannel(
            NotificationChannel(CHANNEL_ID, getString(R.string.channel_playback), NotificationManager.IMPORTANCE_LOW)
                .apply { setShowBadge(false) }
        )
        session = MediaSession(this, "PastelWave").apply {
            setCallback(sessionCallback, main)
            setSessionActivity(contentIntent())
            isActive = true
        }
        renderThread = RenderThread(attrs).also { it.start() }

        if (currentIndex >= 0) loadCurrent(flush = true) // 前回の曲を一時停止状態で準備
        publish()
    }

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_PLAY -> play()
            ACTION_PAUSE -> pause()
            ACTION_NEXT -> next()
            ACTION_PREV -> prev()
            ACTION_STOP -> {
                pause()
                stopForegroundCompat(remove = true)
                hasPlayed = false
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // 最近使ったアプリから消された時：再生中なら続行、止まっていれば終了
        if (!isPlaying) stopSelf()
    }

    override fun onDestroy() {
        renderThread.shutdown()
        unregisterNoisy()
        audioManager.abandonAudioFocusRequest(focusRequest)
        session.release()
        if (wakeLock.isHeld) wakeLock.release()
        stopForegroundCompat(remove = true)
        val h = handle
        handle = 0
        Native.destroy(h)
        super.onDestroy()
    }

    // ------------------------------------------------------------ 公開 API（メインスレッド）

    fun addListener(l: Listener) = listeners.add(l)
    fun removeListener(l: Listener) = listeners.remove(l)

    val state: Int get() = if (handle == 0L) Native.STATE_EMPTY else Native.state(handle)
    val isPlaying: Boolean get() = state == Native.STATE_PLAYING
    val position: Double get() = if (handle == 0L) 0.0 else Native.position(handle)
    val duration: Double get() = if (handle == 0L) 0.0 else Native.duration(handle)

    fun spectrum(out: FloatArray) {
        if (handle != 0L) Native.spectrum(handle, out, outputLatencyFrames)
    }

    fun play() {
        if (handle == 0L) return
        if (Native.state(handle) == Native.STATE_EMPTY && !loadCurrent(flush = true)) return
        if (audioManager.requestAudioFocus(focusRequest) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) return
        if (Native.play(handle)) {
            resumeOnFocusGain = false
            hasPlayed = true
            wakeLock.acquire(6 * 60 * 60 * 1000L)
            registerNoisy()
            // 「開始済み」サービスにしておく（Activity が離れても止まらないように）
            try {
                startService(Intent(this, PlayerService::class.java))
            } catch (e: IllegalStateException) {
                Log.w(TAG, "startService: $e")
            }
            renderThread.wake()
        }
        publish()
    }

    fun pause() = pauseInternal(abandonFocus = true)

    fun toggle() = if (isPlaying) pause() else play()

    fun next() {
        if (Native.playlistNext(handle) < 0) return
        syncPlaylist(); savePlaylist()
        if (loadCurrent(flush = true)) play() else publish()
    }

    fun prev() {
        if (Native.playlistPrev(handle) < 0) return
        syncPlaylist(); savePlaylist()
        if (loadCurrent(flush = true)) play() else publish()
    }

    /** 曲をタップ。旧版は同じ曲を再タップすると「再生中表示なのに無音」になっていた。 */
    fun select(index: Int) {
        if (index == currentIndex && state != Native.STATE_EMPTY) {
            if (!isPlaying) play()
            return
        }
        if (!Native.playlistSelect(handle, index)) return
        syncPlaylist(); savePlaylist()
        if (loadCurrent(flush = true)) play() else publish()
    }

    fun seekTo(secs: Double) {
        if (handle == 0L) return
        Native.seek(handle, secs)
        publish()
    }

    fun seekBy(delta: Double) {
        val d = duration
        val target = (position + delta).coerceAtLeast(0.0)
        seekTo(if (d > 0) target.coerceAtMost(d) else target)
    }

    fun addUris(uris: List<Uri>) {
        if (uris.isEmpty() || handle == 0L) return
        val wasEmpty = state == Native.STATE_EMPTY
        var added = 0
        for (uri in uris) {
            val mime = contentResolver.getType(uri)
            if (mime != null && !mime.startsWith("audio/") && mime != "application/ogg") continue
            try {
                contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (e: SecurityException) {
                // 「共有」経由の URI は永続化できない（アプリ再起動後は読めない場合あり）
                Log.i(TAG, "persist permission unavailable: $uri")
            }
            val name = displayName(uri) ?: uri.lastPathSegment ?: "Unknown"
            Native.playlistAdd(handle, name, uri.toString())
            added++
        }
        if (added == 0) return
        syncPlaylist(); savePlaylist()
        if (wasEmpty && currentIndex >= 0) loadCurrent(flush = true) // 旧版同様：選択するが自動再生はしない
        publish()
    }

    fun remove(id: String) {
        val uri = tracks.firstOrNull { it.id == id }?.uri
        when (Native.playlistRemove(handle, id)) {
            1 -> { // 再生中の曲を削除 → 停止して次の曲を準備
                Native.unload(handle)
                syncPlaylist()
                unregisterNoisy()
                audioManager.abandonAudioFocusRequest(focusRequest)
                if (currentIndex >= 0) loadCurrent(flush = true)
            }
            0 -> syncPlaylist()
            else -> return
        }
        uri?.let { releaseIfUnused(listOf(it)) }
        savePlaylist()
        publish()
    }

    // ------------------------------------------------------------ プレイリスト管理

    /** 作成して切り替える。戻り値はその番号 */
    fun createPlaylist(name: String): Int {
        val i = Native.libraryCreate(handle, name)
        if (i >= 0) switchPlaylist(i) else syncPlaylist()
        savePlaylist()
        publish()
        return i
    }

    fun renamePlaylist(index: Int, name: String): Boolean {
        val ok = Native.libraryRename(handle, index, name)
        if (ok) {
            syncPlaylist(); savePlaylist(); publish()
        }
        return ok
    }

    /** 切り替えると再生を止め、そのプレイリストで前回選んでいた曲を準備する */
    fun switchPlaylist(index: Int) {
        if (index == activePlaylist && state != Native.STATE_EMPTY) return
        if (!Native.librarySwitch(handle, index)) return
        stopPlayback()
        syncPlaylist()
        if (currentIndex >= 0) loadCurrent(flush = true)
        savePlaylist()
        publish()
    }

    /** 曲の並べ替え（再生は止めない） */
    fun moveTrack(from: Int, to: Int): Boolean {
        if (!Native.playlistMove(handle, from, to)) return false
        syncPlaylist(); savePlaylist()
        listeners.forEach { it.onPlayerChanged() }
        return true
    }

    /** プレイリストの並べ替え */
    fun movePlaylist(from: Int, to: Int): Boolean {
        if (!Native.libraryMove(handle, from, to)) return false
        syncPlaylist(); savePlaylist()
        listeners.forEach { it.onPlayerChanged() }
        return true
    }

    /** 最後の 1 つは削除できない（false） */
    fun deletePlaylist(index: Int): Boolean {
        val uris = urisOfPlaylist(index)
        val wasActive = index == activePlaylist
        if (!Native.libraryDelete(handle, index)) return false
        if (wasActive) stopPlayback()
        syncPlaylist()
        if (wasActive && currentIndex >= 0) loadCurrent(flush = true)
        releaseIfUnused(uris)
        savePlaylist()
        publish()
        return true
    }

    private fun stopPlayback() {
        Native.unload(handle) // 再生スレッドは即座に止めて出力を捨てる
        unregisterNoisy()
        audioManager.abandonAudioFocusRequest(focusRequest)
    }

    private fun urisOfPlaylist(index: Int): List<String> = try {
        val arr = JSONObject(Native.libraryExport(handle)).getJSONArray("playlists")
            .getJSONObject(index).getJSONArray("tracks")
        (0 until arr.length()).map { arr.getJSONObject(it).getString("uri") }
    } catch (e: Exception) {
        emptyList()
    }

    /** どのプレイリストでも使われなくなったファイルのアクセス権を返す */
    private fun releaseIfUnused(uris: List<String>) {
        for (u in uris.distinct()) {
            if (Native.libraryUsesUri(handle, u)) continue
            try {
                contentResolver.releasePersistableUriPermission(Uri.parse(u), Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (_: SecurityException) {
            }
        }
    }

    // ------------------------------------------------------------ 内部処理

    private fun pauseInternal(abandonFocus: Boolean) {
        if (handle == 0L) return
        Native.pause(handle) // 0.5 秒フェードアウト → Rust 側で停止
        unregisterNoisy()
        if (abandonFocus) audioManager.abandonAudioFocusRequest(focusRequest)
        publish()
    }

    private fun syncPlaylist() {
        val o = JSONObject(Native.playlistJson(handle))
        val arr = o.getJSONArray("tracks")
        tracks = (0 until arr.length()).map {
            val t = arr.getJSONObject(it)
            TrackItem(t.getString("id"), t.getString("title"), t.getString("uri"))
        }
        currentIndex = o.getInt("current")
        val lib = JSONObject(Native.librarySummary(handle))
        val pls = lib.getJSONArray("playlists")
        playlists = (0 until pls.length()).map {
            val p = pls.getJSONObject(it)
            PlaylistInfo(p.getString("id"), p.getString("name"), p.getInt("count"))
        }
        activePlaylist = lib.getInt("active")
    }

    private fun savePlaylist() {
        getSharedPreferences(PREFS, MODE_PRIVATE).edit()
            .putString(KEY_PLAYLIST, Native.libraryExport(handle))
            .apply()
    }

    private fun loadCurrent(flush: Boolean): Boolean {
        val t = tracks.getOrNull(currentIndex) ?: return false
        val uri = Uri.parse(t.uri)
        val fd = try {
            contentResolver.openFileDescriptor(uri, "r")?.detachFd()
        } catch (e: Exception) {
            Log.w(TAG, "open failed: $uri $e")
            null
        }
        if (fd == null) {
            toast(getString(R.string.cannot_open, t.title))
            return false
        }
        val ext = MimeTypeMap.getSingleton().getExtensionFromMimeType(contentResolver.getType(uri))
            ?: t.uri.substringAfterLast('.', "")
        val ok = Native.load(handle, fd, ext, flush)
        if (!ok) toast(getString(R.string.cannot_play, t.title))
        return ok
    }

    private fun displayName(uri: Uri): String? = try {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) it.getString(0) else null
        }
    } catch (e: Exception) {
        null
    }

    /** 曲の終端（再生スレッドから main に post される） */
    private fun onTrackEnded() {
        if (handle == 0L) return
        // 読めない曲は飛ばす（全部ダメなら止まる）
        repeat(tracks.size.coerceAtLeast(1)) {
            if (Native.playlistNext(handle) < 0) return@repeat
            syncPlaylist()
            if (loadCurrent(flush = false) && Native.play(handle)) {
                savePlaylist()
                renderThread.wake()
                publish()
                return
            }
        }
        savePlaylist()
        pauseInternal(abandonFocus = true)
    }

    /** フェードアウト完了などで再生スレッドが止まった */
    private fun onBecameIdle() {
        if (!isPlaying && wakeLock.isHeld) wakeLock.release()
        publish()
    }

    private fun onFocusChange(change: Int) {
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                resumeOnFocusGain = false
                pauseInternal(abandonFocus = true)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> if (isPlaying) {
                resumeOnFocusGain = true // 通話などが終わったら再開
                pauseInternal(abandonFocus = false)
            }
            AudioManager.AUDIOFOCUS_GAIN -> if (resumeOnFocusGain) {
                resumeOnFocusGain = false
                play()
            }
        }
    }

    private val noisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) pause() // イヤホンが抜けた
        }
    }

    private fun registerNoisy() {
        if (noisyRegistered) return
        val f = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(noisyReceiver, f, RECEIVER_NOT_EXPORTED)
        else registerReceiver(noisyReceiver, f)
        noisyRegistered = true
    }

    private fun unregisterNoisy() {
        if (!noisyRegistered) return
        unregisterReceiver(noisyReceiver)
        noisyRegistered = false
    }

    // ------------------------------------------------------------ MediaSession / 通知

    /** 旧版は play と pause の両方が「トグル」に繋がっていて、イヤホンの再生ボタンで逆に止まることがあった */
    private val sessionCallback = object : MediaSession.Callback() {
        override fun onPlay() = play()
        override fun onPause() = pause()
        override fun onStop() = pause()
        override fun onSkipToNext() = next()
        override fun onSkipToPrevious() = prev()
        override fun onSeekTo(pos: Long) = seekTo(pos / 1000.0)
        override fun onFastForward() = seekBy(10.0)
        override fun onRewind() = seekBy(-10.0)
    }

    private fun publish() {
        if (handle == 0L) return
        val st = Native.state(handle)
        val playing = st == Native.STATE_PLAYING
        val track = tracks.getOrNull(currentIndex)
        val dur = Native.duration(handle)

        val metaKey = "${track?.id}|$dur"
        if (metaKey != lastMetaKey) {
            lastMetaKey = metaKey
            session.setMetadata(
                MediaMetadata.Builder()
                    .putString(MediaMetadata.METADATA_KEY_TITLE, track?.title ?: getString(R.string.app_title))
                    .putString(MediaMetadata.METADATA_KEY_ARTIST, getString(R.string.app_title))
                    .putString(MediaMetadata.METADATA_KEY_ALBUM, "Playlist")
                    .putLong(MediaMetadata.METADATA_KEY_DURATION, (dur * 1000).toLong())
                    .putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, artwork)
                    .build()
            )
        }
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(
                    PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
                        PlaybackState.ACTION_SKIP_TO_NEXT or PlaybackState.ACTION_SKIP_TO_PREVIOUS or
                        PlaybackState.ACTION_SEEK_TO or PlaybackState.ACTION_STOP or
                        PlaybackState.ACTION_FAST_FORWARD or PlaybackState.ACTION_REWIND
                )
                .setState(
                    when {
                        playing -> PlaybackState.STATE_PLAYING
                        track == null -> PlaybackState.STATE_NONE
                        else -> PlaybackState.STATE_PAUSED
                    },
                    (Native.position(handle) * 1000).toLong(),
                    if (playing) 1f else 0f,
                    SystemClock.elapsedRealtime(),
                )
                .build()
        )

        if (track == null || !hasPlayed) {
            stopForegroundCompat(remove = true)
        } else {
            val n = buildNotification(track, playing)
            if (playing) startForegroundCompat(n)
            else {
                stopForegroundCompat(remove = false) // 一時停止中はスワイプで消せる
                postNotification(n)
            }
        }
        listeners.forEach { it.onPlayerChanged() }
    }

    private fun startForegroundCompat(n: Notification) {
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIF_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
            } else {
                startForeground(NOTIF_ID, n)
            }
            isForeground = true
        } catch (e: Exception) {
            // Android 12+ でバックグラウンドからの開始が拒否された場合。再生自体は続行。
            Log.w(TAG, "startForeground: $e")
            postNotification(n)
        }
    }

    private fun stopForegroundCompat(remove: Boolean) {
        if (isForeground) {
            stopForeground(if (remove) STOP_FOREGROUND_REMOVE else STOP_FOREGROUND_DETACH)
            isForeground = false
        }
        if (remove) notificationManager.cancel(NOTIF_ID)
    }

    private fun buildNotification(track: TrackItem, playing: Boolean): Notification =
        Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_note)
            .setLargeIcon(artwork)
            .setContentTitle(track.title)
            .setContentText(getString(R.string.app_title))
            .setContentIntent(contentIntent())
            .setDeleteIntent(serviceIntent(ACTION_STOP, 5))
            .setOngoing(playing)
            .setShowWhen(false)
            .setColor(PASTEL_BG)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .addAction(action(R.drawable.ic_prev, getString(R.string.prev), ACTION_PREV, 1))
            .addAction(
                if (playing) action(R.drawable.ic_pause, getString(R.string.pause), ACTION_PAUSE, 2)
                else action(R.drawable.ic_play, getString(R.string.play), ACTION_PLAY, 3)
            )
            .addAction(action(R.drawable.ic_next, getString(R.string.next), ACTION_NEXT, 4))
            .setStyle(Notification.MediaStyle().setMediaSession(session.sessionToken).setShowActionsInCompactView(0, 1, 2))
            .build()

    private fun action(icon: Int, title: String, act: String, req: Int) =
        Notification.Action.Builder(Icon.createWithResource(this, icon), title, serviceIntent(act, req)).build()

    private fun serviceIntent(act: String, req: Int): PendingIntent = PendingIntent.getService(
        this, req, Intent(this, PlayerService::class.java).setAction(act),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun contentIntent(): PendingIntent = PendingIntent.getActivity(
        this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /** 旧版は placehold.co の画像を読み込んでいた（オフラインだと表示されない）→ ローカル生成 */
    private fun makeArtwork(): Bitmap {
        val s = 512
        val bmp = Bitmap.createBitmap(s, s, Bitmap.Config.ARGB_8888)
        val c = Canvas(bmp)
        c.drawColor(PASTEL_BG)
        val p = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE }
        c.drawCircle(190f, 350f, 58f, p)
        c.drawCircle(350f, 320f, 58f, p)
        c.drawRect(RectF(230f, 140f, 250f, 350f), p)
        c.drawRect(RectF(390f, 110f, 410f, 320f), p)
        val beam = android.graphics.Path().apply {
            moveTo(230f, 140f); lineTo(410f, 110f); lineTo(410f, 160f); lineTo(230f, 190f); close()
        }
        c.drawPath(beam, p)
        return bmp
    }

    /** 通知権限が拒否されていても再生は続ける */
    private fun postNotification(n: Notification) {
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED
        ) return
        notificationManager.notify(NOTIF_ID, n)
    }

    private fun toast(msg: String) = main.post { Toast.makeText(this, msg, Toast.LENGTH_SHORT).show() }

    // ------------------------------------------------------------ 再生スレッド

    /** Rust から PCM を引き出して AudioTrack に書き込む。画面の状態とは無関係に動く。 */
    private inner class RenderThread(private val attrs: AudioAttributes) : Thread("PastelWave-audio") {
        @Volatile private var running = true
        private val lock = ReentrantLock()
        private val signal = lock.newCondition()

        fun wake() = lock.withLock { signal.signalAll() }

        private fun idle(ms: Long) = lock.withLock { signal.await(ms, TimeUnit.MILLISECONDS) }

        fun shutdown() {
            running = false
            wake()
            join(2000)
        }

        override fun run() {
            Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
            var track: AudioTrack? = null
            var rate = 0
            val buf = FloatArray(2 * 1024)
            var wasActive = false
            var idleSince = 0L
            try {
                while (running) {
                    val h = handle
                    if (h == 0L) break
                    if (Native.takeFlush(h)) track?.let { it.pause(); it.flush() }

                    val st = Native.state(h)
                    val active = st == Native.STATE_PLAYING || st == Native.STATE_FADING_OUT
                    if (!active) {
                        if (wasActive) {
                            wasActive = false
                            idleSince = SystemClock.elapsedRealtime()
                            // 削除（EMPTY）だけ即止め。終端（ENDED）と、フェードアウト後の一時停止（PAUSED）は、
                            // バッファに残った音（フェードの最後の約 0.2 秒）を鳴らし切る。
                            // ここで flush すると、フェード途中の音量でプツッと切れる。
                            // トラック自体は下の「1.5 秒無音なら pause」で止まる。
                            if (st != Native.STATE_ENDED && st != Native.STATE_PAUSED) {
                                track?.let { it.pause(); it.flush() }
                            }
                            main.post { onBecameIdle() }
                        } else if (track?.playState == AudioTrack.PLAYSTATE_PLAYING &&
                            SystemClock.elapsedRealtime() - idleSince > 1500
                        ) {
                            track?.pause()
                        }
                        if (Native.takeEnded(h)) main.post { onTrackEnded() }
                        idle(50)
                        continue
                    }
                    wasActive = true

                    val r = Native.sampleRate(h)
                    if (track == null || r != rate) {
                        track?.release()
                        track = buildTrack(r)
                        rate = r
                        if (track == null) {
                            idle(200)
                            continue
                        }
                    }
                    val t = track!!
                    val n = Native.render(h, buf)
                    if (n > 0) {
                        if (t.playState != AudioTrack.PLAYSTATE_PLAYING) t.play()
                        var off = 0
                        val total = n * 2
                        while (off < total && running) {
                            val w = t.write(buf, off, total - off, AudioTrack.WRITE_BLOCKING)
                            if (w <= 0) break
                            off += w
                        }
                        outputLatencyFrames = t.bufferSizeInFrames
                    }
                    if (Native.takeEnded(h)) main.post { onTrackEnded() }
                }
            } catch (e: InterruptedException) {
                // 終了
            } finally {
                track?.release()
            }
        }

        private fun buildTrack(rate: Int): AudioTrack? = try {
            val mask = AudioFormat.CHANNEL_OUT_STEREO
            val enc = AudioFormat.ENCODING_PCM_FLOAT
            val min = AudioTrack.getMinBufferSize(rate, mask, enc).coerceAtLeast(0)
            AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(AudioFormat.Builder().setEncoding(enc).setSampleRate(rate).setChannelMask(mask).build())
                .setBufferSizeInBytes(maxOf(min * 2, rate / 5 * 8)) // 約 200 ms
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_POWER_SAVING) // 画面オフ時の省電力
                .build()
        } catch (e: Exception) {
            Log.e(TAG, "AudioTrack: $e")
            null
        }
    }
}
