//! 再生エンジン：デコード（symphonia）→ ステレオ f32 → ゲインフェード → AudioTrack へ供給。
//!
//! Kotlin 側の AudioTrack スレッドが `render()` を呼んで PCM を引き出す「プル型」。
//! 状態遷移はすべて `inner` のロック下で行うため、旧版（JS）にあった
//! 「一時停止の setTimeout が再開後に発火して止まる」競合は構造的に起きない。

use std::fs::File;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

use crate::spectrum::Tap;

pub const STATE_EMPTY: u8 = 0;
pub const STATE_PAUSED: u8 = 1;
pub const STATE_PLAYING: u8 = 2;
pub const STATE_FADING_OUT: u8 = 3;
pub const STATE_ENDED: u8 = 4;

const FADE_IN_SECS: f32 = 0.8;
const FADE_OUT_SECS: f32 = 0.5;

/// フェードの形（raised cosine）。`level` は 0..1 に直線で進み、実際の音量はこの曲線で決める。
/// 始まりと終わりの傾きが 0 なので、フェードの入口と出口で「カクッ」とならない。
/// 再生再開時も同じ `level` から曲線を逆向きに戻るので、途中でも音量は連続する。
#[inline]
fn fade_curve(level: f32) -> f32 {
    if level >= 1.0 {
        1.0
    } else if level <= 0.0 {
        0.0
    } else {
        0.5 - 0.5 * (std::f32::consts::PI * level).cos()
    }
}

struct Source {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    rate: u32,
    time_base: Option<TimeBase>,
    /// インターリーブ済みステレオ
    buf: Vec<f32>,
    pos: usize,
    sbuf: Option<SampleBuffer<f32>>,
    /// シーク後、この出力フレーム位置までのサンプルを捨てる（Accurate seek）
    skip_until: Option<u64>,
    eof: bool,
    dur_frames: u64,
}

impl Source {
    fn open(file: File, ext: Option<&str>) -> Result<Self, String> {
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(e) = ext.filter(|e| !e.is_empty()) {
            hint.with_extension(e);
        }
        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|e| format!("未対応の形式です: {e}"))?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or("音声トラックがありません")?;
        let params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| format!("デコーダを作成できません: {e}"))?;
        let rate = params.sample_rate.unwrap_or(44_100);
        let time_base = params.time_base;
        let dur_frames = match (params.n_frames, time_base) {
            (Some(n), Some(tb)) => secs_to_frames(time_secs(tb.calc_time(n)), rate),
            (Some(n), None) => n,
            _ => 0,
        };
        Ok(Self {
            track_id: track.id,
            format,
            decoder,
            rate,
            time_base,
            buf: Vec::with_capacity(8192),
            pos: 0,
            sbuf: None,
            skip_until: None,
            eof: false,
            dur_frames,
        })
    }

    fn ts_to_frames(&self, ts: u64) -> u64 {
        match self.time_base {
            Some(tb) => secs_to_frames(time_secs(tb.calc_time(ts)), self.rate),
            None => ts,
        }
    }

    /// 次のパケットをデコードして buf に詰める。終端なら false。
    fn fill(&mut self) -> bool {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return false;
                }
                Err(SymError::ResetRequired) => {
                    // チェーンストリーム等。デコーダを作り直して続行。
                    let params = self
                        .format
                        .tracks()
                        .iter()
                        .find(|t| t.id == self.track_id)
                        .map(|t| t.codec_params.clone());
                    match params.and_then(|p| {
                        symphonia::default::get_codecs()
                            .make(&p, &DecoderOptions::default())
                            .ok()
                    }) {
                        Some(d) => {
                            self.decoder = d;
                            continue;
                        }
                        None => {
                            self.eof = true;
                            return false;
                        }
                    }
                }
                Err(e) => {
                    log::warn!("next_packet: {e}");
                    self.eof = true;
                    return false;
                }
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let ts_frames = self.ts_to_frames(packet.ts());
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(e)) => {
                    log::warn!("壊れたパケットをスキップ: {e}");
                    continue;
                }
                Err(SymError::IoError(_)) => continue,
                Err(e) => {
                    log::warn!("decode: {e}");
                    self.eof = true;
                    return false;
                }
            };
            let spec = *decoded.spec();
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            if spec.rate != self.rate {
                self.rate = spec.rate;
            }
            let need = decoded.capacity() as u64;
            if self
                .sbuf
                .as_ref()
                .is_none_or(|b| (b.capacity() as u64) < need * spec.channels.count() as u64)
            {
                self.sbuf = Some(SampleBuffer::<f32>::new(need, spec));
            }
            let sb = self.sbuf.as_mut().unwrap();
            sb.copy_interleaved_ref(decoded);
            let ch = spec.channels.count().max(1);
            let s = sb.samples();

            let mut start = 0usize;
            if let Some(req) = self.skip_until {
                if ts_frames + frames as u64 <= req {
                    continue;
                }
                if ts_frames < req {
                    start = (req - ts_frames) as usize;
                }
                self.skip_until = None;
            }
            self.buf.clear();
            self.pos = 0;
            for f in start..frames {
                let l = s[f * ch];
                let r = if ch > 1 { s[f * ch + 1] } else { l };
                self.buf.push(l);
                self.buf.push(r);
            }
            if !self.buf.is_empty() {
                return true;
            }
        }
    }

    fn seek(&mut self, secs: f64) -> Result<u64, String> {
        let to = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: Time::from(secs.max(0.0)),
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| format!("seek: {e}"))?;
        self.decoder.reset();
        self.buf.clear();
        self.pos = 0;
        self.eof = false;
        let req = self.ts_to_frames(to.required_ts);
        self.skip_until = Some(req);
        Ok(req)
    }
}

fn time_secs(t: Time) -> f64 {
    t.seconds as f64 + t.frac
}

fn secs_to_frames(secs: f64, rate: u32) -> u64 {
    (secs * rate as f64).round().max(0.0) as u64
}

struct Inner {
    src: Option<Source>,
    gain: f32,
    gain_target: f32,
    gain_step: f32,
}

pub struct Engine {
    inner: Mutex<Inner>,
    state: AtomicU8,
    rate: AtomicU32,
    pos_frames: AtomicU64,
    dur_frames: AtomicU64,
    flush: AtomicBool,
    ended: AtomicBool,
    pub tap: Tap,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                src: None,
                gain: 0.0,
                gain_target: 0.0,
                gain_step: 0.0,
            }),
            state: AtomicU8::new(STATE_EMPTY),
            rate: AtomicU32::new(44_100),
            pos_frames: AtomicU64::new(0),
            dur_frames: AtomicU64::new(0),
            flush: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            tap: Tap::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `flush_output`: false なら AudioTrack に溜まった前曲の末尾を捨てない（曲の自動送り用）
    pub fn load(&self, file: File, ext: Option<&str>, flush_output: bool) -> Result<(), String> {
        let src = Source::open(file, ext)?; // ロック外で probe（再生スレッドを止めない）
        let mut inner = self.lock();
        self.rate.store(src.rate, Ordering::Release);
        self.dur_frames.store(src.dur_frames, Ordering::Release);
        self.pos_frames.store(0, Ordering::Release);
        inner.src = Some(src);
        inner.gain = 0.0;
        inner.gain_target = 0.0;
        inner.gain_step = 0.0;
        self.ended.store(false, Ordering::Release);
        if flush_output {
            self.flush.store(true, Ordering::Release);
            self.tap.clear();
        }
        self.state.store(STATE_PAUSED, Ordering::Release);
        Ok(())
    }

    pub fn unload(&self) {
        let mut inner = self.lock();
        inner.src = None;
        inner.gain = 0.0;
        self.pos_frames.store(0, Ordering::Release);
        self.dur_frames.store(0, Ordering::Release);
        self.flush.store(true, Ordering::Release);
        self.tap.clear();
        self.state.store(STATE_EMPTY, Ordering::Release);
    }

    /// 再生開始（0.8 秒フェードイン）。フェードアウト中なら、そこから戻す。
    pub fn play(&self) -> bool {
        let mut inner = self.lock();
        let rate = self.rate.load(Ordering::Acquire) as f32;
        let st = self.state.load(Ordering::Acquire);
        match st {
            STATE_EMPTY => return false,
            STATE_PLAYING => return true,
            STATE_PAUSED | STATE_ENDED => {
                let at_end = inner
                    .src
                    .as_ref()
                    .is_some_and(|s| s.eof && s.pos >= s.buf.len());
                if at_end || st == STATE_ENDED {
                    self.seek_locked(&mut inner, 0.0);
                }
                inner.gain = 0.0;
            }
            _ => {} // FADING_OUT: 現在のゲインから戻す
        }
        inner.gain_target = 1.0;
        inner.gain_step = 1.0 / (FADE_IN_SECS * rate);
        self.ended.store(false, Ordering::Release);
        self.state.store(STATE_PLAYING, Ordering::Release);
        true
    }

    /// 一時停止（0.5 秒フェードアウト後に停止）。
    pub fn pause(&self) {
        let mut inner = self.lock();
        if self.state.load(Ordering::Acquire) != STATE_PLAYING {
            return;
        }
        if inner.gain <= 0.0 {
            self.state.store(STATE_PAUSED, Ordering::Release);
            return;
        }
        let rate = self.rate.load(Ordering::Acquire) as f32;
        inner.gain_target = 0.0;
        inner.gain_step = -1.0 / (FADE_OUT_SECS * rate);
        self.state.store(STATE_FADING_OUT, Ordering::Release);
    }

    pub fn seek(&self, secs: f64) {
        let mut inner = self.lock();
        self.seek_locked(&mut inner, secs);
        if self.state.load(Ordering::Acquire) == STATE_ENDED {
            self.state.store(STATE_PAUSED, Ordering::Release);
        }
    }

    fn seek_locked(&self, inner: &mut Inner, secs: f64) {
        let Some(src) = inner.src.as_mut() else {
            return;
        };
        let rate = src.rate as f64;
        let dur = self.dur_frames.load(Ordering::Acquire);
        let mut secs = secs.max(0.0);
        if dur > 0 {
            // 終端ちょうどへのシークは失敗する形式があるので手前で止める
            secs = secs.min((dur as f64 / rate - 0.05).max(0.0));
        }
        match src.seek(secs) {
            Ok(f) => self.pos_frames.store(f, Ordering::Release),
            Err(e) => {
                log::warn!("{e}");
                if secs > 0.0 {
                    src.eof = true;
                }
            }
        }
        self.flush.store(true, Ordering::Release);
        self.tap.clear();
    }

    /// AudioTrack スレッドから呼ぶ。`out` はインターリーブ済みステレオ。戻り値は書いたフレーム数。
    pub fn render(&self, out: &mut [f32]) -> usize {
        let st0 = self.state.load(Ordering::Acquire);
        if st0 != STATE_PLAYING && st0 != STATE_FADING_OUT {
            return 0;
        }
        let mut guard = self.lock();
        let st = self.state.load(Ordering::Acquire); // ロック後に再確認
        if st != STATE_PLAYING && st != STATE_FADING_OUT {
            return 0;
        }
        let inner = &mut *guard;
        let Some(src) = inner.src.as_mut() else {
            return 0;
        };
        let max = out.len() / 2;
        let mut n = 0usize;
        let mut faded_out = false;
        while n < max {
            if src.pos >= src.buf.len() {
                if src.eof || !src.fill() {
                    break;
                }
                continue;
            }
            let l = src.buf[src.pos];
            let r = src.buf[src.pos + 1];
            src.pos += 2;
            if inner.gain != inner.gain_target {
                inner.gain += inner.gain_step;
                if (inner.gain_step > 0.0 && inner.gain >= inner.gain_target)
                    || (inner.gain_step < 0.0 && inner.gain <= inner.gain_target)
                {
                    inner.gain = inner.gain_target;
                }
            }
            let g = fade_curve(inner.gain);
            out[2 * n] = l * g;
            out[2 * n + 1] = r * g;
            n += 1;
            if st == STATE_FADING_OUT && inner.gain <= 0.0 {
                faded_out = true;
                break;
            }
        }
        if src.rate != self.rate.load(Ordering::Relaxed) {
            self.rate.store(src.rate, Ordering::Release);
        }
        let at_end = src.eof && src.pos >= src.buf.len();
        self.tap.push_stereo(&out[..2 * n]);
        self.pos_frames.fetch_add(n as u64, Ordering::AcqRel);

        if faded_out {
            self.state.store(STATE_PAUSED, Ordering::Release);
        } else if at_end {
            if st == STATE_PLAYING {
                self.state.store(STATE_ENDED, Ordering::Release);
                self.ended.store(true, Ordering::Release);
            } else {
                // 一時停止中に終端：自動で次曲へは進めない
                self.state.store(STATE_PAUSED, Ordering::Release);
            }
        }
        n
    }

    pub fn state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }
    pub fn sample_rate(&self) -> u32 {
        self.rate.load(Ordering::Acquire)
    }
    pub fn position_secs(&self) -> f64 {
        let p = self.pos_frames.load(Ordering::Acquire) as f64 / self.sample_rate() as f64;
        let d = self.duration_secs();
        if d > 0.0 {
            p.min(d)
        } else {
            p
        }
    }
    /// 0 = 不明
    pub fn duration_secs(&self) -> f64 {
        self.dur_frames.load(Ordering::Acquire) as f64 / self.sample_rate() as f64
    }
    pub fn take_flush(&self) -> bool {
        self.flush.swap(false, Ordering::AcqRel)
    }
    pub fn take_ended(&self) -> bool {
        self.ended.swap(false, Ordering::AcqRel)
    }
}
