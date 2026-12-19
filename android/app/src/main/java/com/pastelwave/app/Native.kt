package com.pastelwave.app

/** Rust コア（rust/src/lib.rs）への JNI 宣言。シグネチャは lib.rs と 1:1 対応。 */
object Native {
    init {
        System.loadLibrary("pastelwave_core")
    }

    const val STATE_EMPTY = 0
    const val STATE_PAUSED = 1
    const val STATE_PLAYING = 2
    const val STATE_FADING_OUT = 3
    const val STATE_ENDED = 4

    const val SPECTRUM_POINTS = 181

    @JvmStatic external fun create(): Long
    @JvmStatic external fun destroy(h: Long)

    // プレイリスト
    @JvmStatic external fun playlistJson(h: Long): String
    @JvmStatic external fun playlistAdd(h: Long, title: String, uri: String): String
    /** -1: 無し / 0: 他の曲を削除 / 1: 再生中の曲を削除 */
    @JvmStatic external fun playlistRemove(h: Long, id: String): Int
    @JvmStatic external fun playlistSelect(h: Long, index: Int): Boolean
    @JvmStatic external fun playlistNext(h: Long): Int
    @JvmStatic external fun playlistPrev(h: Long): Int
    @JvmStatic external fun playlistCurrent(h: Long): Int

    // ライブラリ（複数プレイリスト）。Index はプレイリストの番号
    @JvmStatic external fun libraryExport(h: Long): String
    /** 新旧どちらの保存形式も可 */
    @JvmStatic external fun libraryRestore(h: Long, json: String)
    /** {"active":n,"playlists":[{"id","name","count"}]} */
    @JvmStatic external fun librarySummary(h: Long): String
    @JvmStatic external fun libraryCreate(h: Long, name: String): Int
    @JvmStatic external fun libraryRename(h: Long, index: Int, name: String): Boolean
    /** 最後の 1 つは削除できない（false） */
    @JvmStatic external fun libraryDelete(h: Long, index: Int): Boolean
    @JvmStatic external fun librarySwitch(h: Long, index: Int): Boolean
    @JvmStatic external fun libraryMove(h: Long, from: Int, to: Int): Boolean
    @JvmStatic external fun playlistMove(h: Long, from: Int, to: Int): Boolean
    @JvmStatic external fun libraryUsesUri(h: Long, uri: String): Boolean

    // エンジン
    /** fd の所有権は Rust に移る。flush=false なら前曲の残りを捨てない（自動送り用） */
    @JvmStatic external fun load(h: Long, fd: Int, ext: String, flush: Boolean): Boolean
    @JvmStatic external fun unload(h: Long)
    @JvmStatic external fun play(h: Long): Boolean
    @JvmStatic external fun pause(h: Long)
    @JvmStatic external fun seek(h: Long, secs: Double)
    @JvmStatic external fun state(h: Long): Int
    @JvmStatic external fun position(h: Long): Double
    @JvmStatic external fun duration(h: Long): Double
    @JvmStatic external fun sampleRate(h: Long): Int
    /** buf: インターリーブ済みステレオ。戻り値はフレーム数 */
    @JvmStatic external fun render(h: Long, buf: FloatArray): Int
    @JvmStatic external fun takeFlush(h: Long): Boolean
    @JvmStatic external fun takeEnded(h: Long): Boolean
    /** out: 長さ 181 */
    @JvmStatic external fun spectrum(h: Long, out: FloatArray, delayFrames: Int)
}
