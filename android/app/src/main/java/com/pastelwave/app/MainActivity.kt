package com.pastelwave.app

import android.animation.ObjectAnimator
import android.animation.ValueAnimator
import android.app.Activity
import android.app.AlertDialog
import android.content.ComponentName
import android.content.Intent
import android.content.ServiceConnection
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.view.Choreographer
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.animation.LinearInterpolator
import android.widget.BaseAdapter
import android.widget.EditText
import android.widget.PopupMenu
import android.widget.Toast
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.SeekBar
import android.widget.TextView
import kotlin.math.min

class MainActivity : Activity(), PlayerService.Listener {

    private companion object {
        const val REQ_PICK = 1
    }

    private var service: PlayerService? = null
    private var resumed = false
    private var userSeeking = false
    private var pendingUris: List<Uri> = emptyList()
    private val spectrum = FloatArray(Native.SPECTRUM_POINTS)

    private lateinit var card: LinearLayout
    private lateinit var wave: WaveView
    private lateinit var placeholder: View
    private lateinit var title: TextView
    private lateinit var subtitle: TextView
    private lateinit var timeNow: TextView
    private lateinit var timeTotal: TextView
    private lateinit var seek: SeekBar
    private lateinit var playButton: ImageButton
    private lateinit var list: ListView
    private lateinit var empty: View
    private lateinit var playlistName: TextView
    private var playlistDialog: AlertDialog? = null
    private val playlistAdapter = PlaylistAdapter()
    private val adapter = TrackAdapter()

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
            val s = (binder as PlayerService.LocalBinder).service
            service = s
            s.addListener(this@MainActivity)
            if (pendingUris.isNotEmpty()) {
                s.addUris(pendingUris)
                pendingUris = emptyList()
            }
            onPlayerChanged()
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            service = null
        }
    }

    private val frame = object : Choreographer.FrameCallback {
        override fun doFrame(frameTimeNanos: Long) {
            tick()
            if (resumed) Choreographer.getInstance().postFrameCallback(this)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)

        val root = findViewById<View>(R.id.root)
        root.setOnApplyWindowInsetsListener { v, insets ->
            val pad = (16 * resources.displayMetrics.density).toInt()
            if (Build.VERSION.SDK_INT >= 30) {
                val b = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                v.setPadding(b.left + pad, b.top + pad, b.right + pad, b.bottom + pad)
            } else {
                @Suppress("DEPRECATION")
                v.setPadding(
                    insets.systemWindowInsetLeft + pad, insets.systemWindowInsetTop + pad,
                    insets.systemWindowInsetRight + pad, insets.systemWindowInsetBottom + pad,
                )
            }
            insets
        }

        card = findViewById(R.id.card)
        card.clipToOutline = true // 角丸で子ビューを切り抜く
        wave = findViewById(R.id.wave)
        placeholder = findViewById(R.id.placeholder)
        title = findViewById(R.id.title)
        subtitle = findViewById(R.id.subtitle)
        timeNow = findViewById(R.id.time_now)
        timeTotal = findViewById(R.id.time_total)
        seek = findViewById(R.id.seek)
        playButton = findViewById(R.id.btn_play)
        list = findViewById(R.id.playlist)
        empty = findViewById(R.id.empty)
        playlistName = findViewById(R.id.playlist_name)
        findViewById<View>(R.id.btn_menu).setOnClickListener { showPlaylistManager() }

        // タブレットでは旧版同様 最大幅 448dp
        root.addOnLayoutChangeListener { _, l, _, r, _, _, _, _, _ ->
            val maxW = (448 * resources.displayMetrics.density).toInt()
            val avail = r - l - root.paddingLeft - root.paddingRight
            val w = min(maxW, avail)
            if (w > 0 && card.layoutParams.width != w) {
                card.post { card.layoutParams = card.layoutParams.apply { width = w } }
            }
        }

        list.adapter = adapter
        list.setOnItemClickListener { _, _, pos, _ -> service?.select(pos) }
        // 長押し → ドラッグで曲順を変更
        DragReorder(list, { from, to -> service?.moveTrack(from, to) == true }) { pos ->
            adapter.dragPosition = pos
            adapter.notifyDataSetChanged()
        }.attach()

        playButton.setOnClickListener { service?.toggle() }
        findViewById<View>(R.id.btn_back10).setOnClickListener { service?.seekBy(-10.0) }
        findViewById<View>(R.id.btn_fwd10).setOnClickListener { service?.seekBy(10.0) }
        findViewById<View>(R.id.btn_add).setOnClickListener { pickAudio() }
        findViewById<View>(R.id.empty_add).setOnClickListener { pickAudio() }

        seek.max = 1000
        seek.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(sb: SeekBar, progress: Int, fromUser: Boolean) {
                if (fromUser) timeNow.text = fmt(progress / 1000.0 * (service?.duration ?: 0.0))
            }

            override fun onStartTrackingTouch(sb: SeekBar) {
                userSeeking = true
            }

            override fun onStopTrackingTouch(sb: SeekBar) {
                val s = service
                val d = s?.duration ?: 0.0
                if (s != null && d > 0) s.seekTo(sb.progress / 1000.0 * d)
                userSeeking = false
            }
        })

        if (savedInstanceState == null && Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 2)
        }
        if (savedInstanceState == null) handleShareIntent(intent) // 再生成時の二重追加を防ぐ
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleShareIntent(intent)
    }

    override fun onStart() {
        super.onStart()
        bindService(Intent(this, PlayerService::class.java), connection, BIND_AUTO_CREATE)
    }

    override fun onStop() {
        playlistDialog?.dismiss()
        service?.removeListener(this)
        unbindService(connection)
        service = null
        super.onStop()
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        Choreographer.getInstance().postFrameCallback(frame)
    }

    override fun onPause() {
        // 画面が見えない間は波形計算を止める（音は Service が鳴らし続ける）
        resumed = false
        Choreographer.getInstance().removeFrameCallback(frame)
        super.onPause()
    }

    // ------------------------------------------------------------ ファイル追加

    private fun pickAudio() {
        val i = Intent(Intent.ACTION_OPEN_DOCUMENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType("audio/*")
            .putExtra(Intent.EXTRA_MIME_TYPES, arrayOf("audio/*", "application/ogg"))
            .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
        startActivityForResult(i, REQ_PICK)
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQ_PICK || resultCode != RESULT_OK || data == null) return
        val uris = mutableListOf<Uri>()
        val clip = data.clipData
        if (clip != null) {
            for (k in 0 until clip.itemCount) clip.getItemAt(k).uri?.let { uris.add(it) }
        } else {
            data.data?.let { uris.add(it) }
        }
        addUris(uris)
    }

    private fun handleShareIntent(intent: Intent?) {
        intent ?: return
        val uris: List<Uri> = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(sharedUri(intent))
            Intent.ACTION_SEND_MULTIPLE -> sharedUris(intent)
            else -> return
        }
        addUris(uris)
    }

    @Suppress("DEPRECATION")
    private fun sharedUri(intent: Intent): Uri? =
        if (Build.VERSION.SDK_INT >= 33) intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
        else intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)

    @Suppress("DEPRECATION")
    private fun sharedUris(intent: Intent): List<Uri> =
        (if (Build.VERSION.SDK_INT >= 33) intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
        else intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)) ?: emptyList()

    private fun addUris(uris: List<Uri>) {
        if (uris.isEmpty()) return
        val s = service
        if (s != null) s.addUris(uris) else pendingUris = pendingUris + uris
    }

    // ------------------------------------------------------------ 画面更新

    private var lastPlaying: Boolean? = null
    private var lastNow = ""
    private var lastTotal = ""

    /** 毎フレーム：再生位置と波形 */
    private fun tick() {
        val s = service ?: return
        val st = s.state
        val playing = st == Native.STATE_PLAYING
        val pos = s.position
        val dur = s.duration

        if (!userSeeking) {
            seek.progress = if (dur > 0) ((pos / dur) * 1000).toInt().coerceIn(0, 1000) else 0
            fmt(pos).let { if (it != lastNow) { lastNow = it; timeNow.text = it } }
        }
        fmt(dur).let { if (it != lastTotal) { lastTotal = it; timeTotal.text = it } }

        if (st == Native.STATE_PLAYING || st == Native.STATE_FADING_OUT) {
            s.spectrum(spectrum)
            wave.update(spectrum)
        } else {
            wave.clear()
        }

        if (playing != lastPlaying) {
            lastPlaying = playing
            playButton.setImageResource(if (playing) R.drawable.ic_pause else R.drawable.ic_play)
            playButton.contentDescription = getString(if (playing) R.string.pause else R.string.play)
            title.isSelected = playing // 旧版同様、再生中だけマーキーを流す
            adapter.notifyDataSetChanged()
        }
    }

    private var lastCurrent = -2

    override fun onPlayerChanged() {
        val s = service ?: return
        val track = s.tracks.getOrNull(s.currentIndex)
        val hasTrack = track != null
        wave.visibility = if (hasTrack) View.VISIBLE else View.GONE
        placeholder.visibility = if (hasTrack) View.GONE else View.VISIBLE
        title.text = track?.let { "${it.title}  ***  ${it.title}  ***  " } ?: getString(R.string.app_title)
        subtitle.setText(if (hasTrack) R.string.now_playing else R.string.add_hint)
        seek.isEnabled = hasTrack
        empty.visibility = if (s.tracks.isEmpty()) View.VISIBLE else View.GONE
        list.visibility = if (s.tracks.isEmpty()) View.GONE else View.VISIBLE
        adapter.notifyDataSetChanged()
        playlistName.text = s.playlists.getOrNull(s.activePlaylist)?.name ?: getString(R.string.playlist)
        playlistAdapter.notifyDataSetChanged()
        if (s.currentIndex != lastCurrent) {
            lastCurrent = s.currentIndex
            if (s.currentIndex >= 0 && adapter.dragPosition < 0) list.smoothScrollToPosition(s.currentIndex)
        }
        lastPlaying = null // 次フレームでボタン表示を更新
    }

    // ------------------------------------------------------------ プレイリスト管理

    private fun showPlaylistManager() {
        if (service == null) return
        val v = LayoutInflater.from(this).inflate(R.layout.dialog_playlists, null)
        val lv = v.findViewById<ListView>(R.id.playlists)
        lv.adapter = playlistAdapter
        lv.setOnItemClickListener { _, _, pos, _ ->
            service?.switchPlaylist(pos)
            playlistDialog?.dismiss()
        }
        // 長押し → ドラッグでプレイリストの順番を変更
        DragReorder(lv, { from, to -> service?.movePlaylist(from, to) == true }) { pos ->
            playlistAdapter.dragPosition = pos
            playlistAdapter.notifyDataSetChanged()
        }.attach()
        v.findViewById<View>(R.id.new_playlist).setOnClickListener {
            askName(R.string.new_playlist, "") { name ->
                service?.createPlaylist(name)
                playlistDialog?.dismiss()
            }
        }
        playlistDialog = AlertDialog.Builder(this, R.style.Theme_PastelWave_Dialog)
            .setView(v)
            .setOnDismissListener { playlistDialog = null }
            .show()
    }

    private fun showPlaylistMenu(anchor: View, index: Int) {
        val s = service ?: return
        val info = s.playlists.getOrNull(index) ?: return
        PopupMenu(this, anchor).apply {
            menu.add(0, 1, 0, R.string.rename)
            menu.add(0, 2, 1, R.string.delete_playlist)
            setOnMenuItemClickListener { item ->
                when (item.itemId) {
                    1 -> askName(R.string.rename, info.name) { name -> service?.renamePlaylist(index, name) }
                    2 -> confirmDelete(index, info.name)
                }
                true
            }
            show()
        }
    }

    private fun confirmDelete(index: Int, name: String) {
        if ((service?.playlists?.size ?: 0) <= 1) {
            Toast.makeText(this, R.string.cannot_delete_last, Toast.LENGTH_SHORT).show()
            return
        }
        AlertDialog.Builder(this, R.style.Theme_PastelWave_Dialog)
            .setTitle(R.string.delete_playlist)
            .setMessage(getString(R.string.delete_playlist_confirm, name))
            .setPositiveButton(R.string.delete) { _, _ -> service?.deletePlaylist(index) }
            .setNegativeButton(R.string.cancel, null)
            .show()
    }

    private fun askName(titleRes: Int, initial: String, onOk: (String) -> Unit) {
        val v = LayoutInflater.from(this).inflate(R.layout.dialog_name, null)
        val input = v.findViewById<EditText>(R.id.name_input)
        input.setText(initial)
        input.setSelection(initial.length)
        val d = AlertDialog.Builder(this, R.style.Theme_PastelWave_Dialog)
            .setTitle(titleRes)
            .setView(v)
            .setPositiveButton(R.string.ok) { _, _ -> onOk(input.text.toString()) }
            .setNegativeButton(R.string.cancel, null)
            .create()
        d.window?.setSoftInputMode(android.view.WindowManager.LayoutParams.SOFT_INPUT_STATE_VISIBLE)
        d.show()
        input.requestFocus()
    }

    private inner class PlaylistAdapter : BaseAdapter() {
        var dragPosition = -1
        private val items get() = service?.playlists ?: emptyList()

        override fun getCount() = items.size
        override fun getItem(position: Int) = items[position]
        override fun getItemId(position: Int) = position.toLong()

        override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
            val v = convertView ?: LayoutInflater.from(parent.context).inflate(R.layout.item_playlist, parent, false)
            val p = items[position]
            val active = service?.activePlaylist == position
            v.setBackgroundResource(if (active) R.drawable.bg_item_current else R.drawable.bg_item)
            val mark = v.findViewById<ImageView>(R.id.active_mark)
            mark.setBackgroundResource(if (active) R.drawable.bg_num_current else R.drawable.bg_num)
            mark.setImageResource(if (active) R.drawable.ic_check else R.drawable.ic_note)
            v.findViewById<TextView>(R.id.pl_name).apply {
                text = p.name
                setTextColor(getColor(if (active) R.color.pastel_bg else R.color.pastel_dark))
            }
            v.findViewById<TextView>(R.id.pl_count).text = getString(R.string.track_count, p.count)
            v.findViewById<View>(R.id.pl_more).setOnClickListener { showPlaylistMenu(it, position) }
            styleDragged(v, position == dragPosition)
            return v
        }
    }

    private fun fmt(secs: Double): String {
        if (secs.isNaN() || secs <= 0) return "0:00"
        val t = secs.toInt()
        return "%d:%02d".format(t / 60, t % 60)
    }

    // ------------------------------------------------------------ プレイリスト表示

    /** ドラッグ中の行：少し浮かせて色を付ける（影は使わない） */
    private fun styleDragged(v: View, dragged: Boolean) {
        v.scaleX = if (dragged) 1.03f else 1f
        v.scaleY = if (dragged) 1.03f else 1f
        if (dragged) v.setBackgroundResource(R.drawable.bg_item_drag)
    }

    private inner class TrackAdapter : BaseAdapter() {
        var dragPosition = -1
        private val tracks get() = service?.tracks ?: emptyList()

        override fun getCount() = tracks.size
        override fun getItem(position: Int) = tracks[position]
        override fun getItemId(position: Int) = position.toLong()

        override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
            val v = convertView ?: LayoutInflater.from(parent.context).inflate(R.layout.item_track, parent, false)
            val t = tracks[position]
            val s = service
            val isCurrent = s?.currentIndex == position
            val playing = isCurrent && s?.isPlaying == true

            v.setBackgroundResource(if (isCurrent) R.drawable.bg_item_current else R.drawable.bg_item)
            val num = v.findViewById<TextView>(R.id.num)
            val spinner = v.findViewById<View>(R.id.spinner)
            val titleView = v.findViewById<TextView>(R.id.track_title)
            num.text = (position + 1).toString()
            num.setBackgroundResource(if (isCurrent) R.drawable.bg_num_current else R.drawable.bg_num)
            num.setTextColor(getColor(if (isCurrent) R.color.white else R.color.pastel_dark))
            titleView.text = t.title
            titleView.setTextColor(getColor(if (isCurrent) R.color.pastel_bg else R.color.pastel_dark))

            num.visibility = if (playing) View.INVISIBLE else View.VISIBLE
            spinner.visibility = if (playing) View.VISIBLE else View.GONE
            v.findViewById<View>(R.id.spinner_bg).visibility = if (playing) View.VISIBLE else View.GONE
            val anim = spinner.getTag(R.id.spinner) as? ObjectAnimator
            if (playing && anim == null) {
                spinner.setTag(R.id.spinner, ObjectAnimator.ofFloat(spinner, View.ROTATION, 0f, 360f).apply {
                    duration = 4000
                    repeatCount = ValueAnimator.INFINITE
                    interpolator = LinearInterpolator()
                    start()
                })
            } else if (!playing && anim != null) {
                anim.cancel()
                spinner.setTag(R.id.spinner, null)
            }

            // 旧版はホバー時のみ表示 → タッチ端末では見えなかった。常時表示に。
            v.findViewById<ImageView>(R.id.delete).setOnClickListener { service?.remove(t.id) }
            styleDragged(v, position == dragPosition)
            return v
        }
    }
}
