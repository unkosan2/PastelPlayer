# PastelWave 2.0（Rust コア＋ネイティブ Android）
## スクリーンショット
![デモ画面](assets/Screenshot_20261219-213236.png)

## 📥 ダウンロード
[最新版をダウンロード](https://github.com/unkosan2/PastelPlayer/releases/latest)

旧版（Capacitor／WebView／React）を作り直したもの。音声処理はすべて Rust で、Kotlin は Android API との橋渡しだけを担当する。

```
rust/        Rust コア（デコード・再生・フェード・シーク・プレイリスト・波形 FFT・JNI）
  src/engine.rs     symphonia でデコード → AudioTrack へ PCM を供給
  src/spectrum.rs   旧 Web Audio AnalyserNode と同じ計算（FFT 4096・平滑化 0.88）
  src/playlist.rs   プレイリスト
  src/library.rs    複数プレイリストの管理（JSON で永続化）
  src/lib.rs        JNI エクスポート（Kotlin の Native.kt と 1:1）
  tests/            結合テスト＋テスト用音源（mp3/m4a/ogg/flac/wav）
android/     Kotlin（約 1,100 行。うち画面 約 400 行、AndroidX 依存なし）
  PlayerService.kt  Foreground Service・MediaSession・通知・オーディオフォーカス・再生スレッド
  MainActivity.kt   画面（旧版のデザインを再現）
  WaveView.kt       波形描画
```

## 対応形式
MP3 / AAC・M4A / OGG Vorbis / FLAC / WAV（PCM・ADPCM）

## ビルド手順

1. **Android Studio**（Ladybug 以降）で SDK Manager を開き、**NDK (Side by side)** をインストールする
2. **Rust** を入れて Android 用のターゲットと cargo-ndk を追加する
   ```sh
   rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
   cargo install cargo-ndk
   ```
   cargo-ndk が NDK を見つけられない場合は、環境変数 `ANDROID_NDK_HOME` に NDK のフォルダを指定する（例: `~/Android/Sdk/ndk/27.x.x`）
3. Android Studio で `android/` フォルダを開いて ▶ Run を押す。
   コマンドラインでビルドする場合は `cd android && ./gradlew assembleDebug` を実行する

ビルド時に Gradle が `cargo ndk` を自動で実行し、`app/src/main/jniLibs/` に `.so` を置く。
Rust をビルドし直さない場合は `-PskipRust` を付ける。

> **注意：** 旧版とは署名の鍵が違う可能性が高いので、インストールの前に**旧版をアンインストール**してください。旧版のプレイリストは元々保存されていなかったため、失われるデータはありません。

## テスト
```sh
cd rust && cargo test     # 単体テスト 10 件・結合テスト 12 件
```

## 旧版から直したバグ

| # | 症状 | 原因 | 対応 |
|---|---|---|---|
| 1 | 画面を消したりアプリを切り替えたりすると音が止まる | WebView と Web Audio はバックグラウンドで一時停止される。Foreground Service も無かった | ネイティブの Foreground Service（mediaPlayback）で AudioTrack に再生させる。WakeLock も保持 |
| 2 | 一時停止してから 0.5 秒以内に再生を押すと、表示は「再生中」のまま止まる | フェード用の `setTimeout(pause, 500)` がキャンセルされずに後から発火していた | フェードを Rust の状態機械で処理し、フェードアウト中に再生を押すとそこから戻す |
| 3 | イヤホンやロック画面の「再生」で逆に止まることがある | MediaSession の play と pause の両方がトグルにつながっていた | play と pause を別々に処理する |
| 4 | 再生中の曲をもう一度タップすると「再生中」表示なのに無音になる | 選択中の番号が変わらないので読み込みの処理が動かず、表示だけ再生中になっていた | 同じ曲をタップした時は、止まっていれば再生する |
| 5 | 1 曲だけのプレイリストで曲が終わると、「再生中」表示のまま止まる | 次の曲番号が同じになるので処理が走らなかった | 1 曲だけならその曲をリピートする |
| 6 | 曲の長さを読み込む前に +10 秒を押すと 0 秒に戻る | 長さ（0）で位置を上限処理していた | 長さが不明な時は上限をかけない |
| 7 | 長さ不明の時にシークバーが壊れる（NaN%） | 0 で割っていた | ガードを追加 |
| 8 | スマホで削除ボタンが見えない | ホバーした時だけ表示する設計だった | 常に表示する |
| 9 | アプリを再起動するとプレイリストが消える | blob URL を使っていた | ファイルの永続アクセス権を取得し、プレイリストを JSON で保存する |
| 10 | オフラインだと通知のジャケット画像やアイコンが出ない | placehold.co から画像を取得していた | 画像を端末内で生成する。INTERNET 権限と allowMixedContent も削除 |
| 11 | 曲が切り替わる時に前の曲の末尾が切れる | （新しい設計で起きうる問題を事前に対策） | 自動で次の曲へ進む時は出力バッファを捨てない |
| 12 | 一時停止のフェードアウトが途中で「プツッ」と切れる／終わり際に急に落ちる | フェードの最後の約 0.2 秒がバッファに残ったまま `flush` で捨てられていた。音量カーブも直線だった | バッファの残りを鳴らし切る。音量カーブを raised cosine（始まりと終わりがなめらか）にした |

追加した機能：
- ☰ ボタンで複数のプレイリストを管理（作成・名前変更・削除・切り替え）。旧版の保存データは自動で移行される
- 長押し→ドラッグで、プレイリストの順番と曲順を並べ替え

追加した標準的な動作：
- 通話などで音声フォーカスを失ったら一時停止し、通話が終わったら再開する
- イヤホンが抜けたら一時停止する
- 通知とロック画面から操作できる（前の曲・再生/一時停止・次の曲・シーク）
- 「共有」から曲を追加できる
- 画面が見えていない間は波形の計算を止めて、電池の消費を抑える

## サードパーティ
- フォント [Nunito](https://github.com/googlefonts/nunito)（SIL Open Font License 1.1）— `licenses/Nunito-OFL.txt`
- Rust クレート：symphonia（MPL-2.0）、realfft（MIT/Apache-2.0）、jni（MIT/Apache-2.0）、serde / serde_json（MIT/Apache-2.0）ほか
