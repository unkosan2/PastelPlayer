//! 波形ビジュアライザ。旧版の Web Audio AnalyserNode（fftSize 4096, smoothing 0.88,
//! Blackman 窓, -100〜-30 dB → 0〜255）と描画前処理を Rust で再現する。

use std::sync::Arc;
use std::sync::Mutex;

use realfft::{RealFftPlanner, RealToComplex};

pub const FFT_SIZE: usize = 4096;
pub const POINTS: usize = 181; // 旧版の Pa = 180 → 0..=180
const SMOOTHING: f32 = 0.88;
const MIN_DB: f32 = -100.0;
const MAX_DB: f32 = -30.0;
const RING: usize = 1 << 16; // 約 1.4 秒 @48kHz：出力遅延ぶん遡って読める

/// 再生スレッドが書き、UI が読むモノラルのリングバッファ。
pub struct Tap {
    inner: Mutex<TapInner>,
}

struct TapInner {
    ring: Vec<f32>,
    written: u64,
}

impl Default for Tap {
    fn default() -> Self {
        Self::new()
    }
}

impl Tap {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(TapInner {
                ring: vec![0.0; RING],
                written: 0,
            }),
        }
    }

    pub fn clear(&self) {
        let mut t = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        t.ring.iter_mut().for_each(|s| *s = 0.0);
        t.written = 0;
    }

    pub fn push_stereo(&self, interleaved: &[f32]) {
        let mut t = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        for fr in interleaved.chunks_exact(2) {
            let i = (t.written as usize) & (RING - 1);
            t.ring[i] = (fr[0] + fr[1]) * 0.5;
            t.written += 1;
        }
    }

    /// 末尾から `delay` フレーム遡った位置までの直近 FFT_SIZE サンプルを取り出す。
    fn read(&self, delay: u64, out: &mut [f32]) {
        let t = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let delay = delay.min((RING - FFT_SIZE) as u64);
        let end = t.written.saturating_sub(delay);
        let n = out.len() as u64;
        for (k, o) in out.iter_mut().enumerate() {
            let idx = end as i64 - n as i64 + k as i64;
            *o = if idx < 0 || (t.written - idx as u64) > RING as u64 {
                0.0
            } else {
                t.ring[(idx as usize) & (RING - 1)]
            };
        }
    }
}

pub struct Analyzer {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    input: Vec<f32>,
    spectrum: Vec<realfft::num_complex::Complex<f32>>,
    scratch: Vec<realfft::num_complex::Complex<f32>>,
    smoothed: Vec<f32>,
    bytes: Vec<u8>,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl Analyzer {
    pub fn new() -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let n = FFT_SIZE as f32;
        let window = (0..FFT_SIZE)
            .map(|i| {
                let x = i as f32 / n;
                0.42 - 0.5 * (2.0 * std::f32::consts::PI * x).cos()
                    + 0.08 * (4.0 * std::f32::consts::PI * x).cos()
            })
            .collect();
        Self {
            input: fft.make_input_vec(),
            spectrum: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            fft,
            window,
            smoothed: vec![0.0; FFT_SIZE / 2],
            bytes: vec![0; FFT_SIZE / 2],
        }
    }

    pub fn reset(&mut self) {
        self.smoothed.iter_mut().for_each(|v| *v = 0.0);
    }

    /// AnalyserNode.getByteFrequencyData 相当
    fn byte_frequency_data(&mut self, tap: &Tap, delay: u64) -> &[u8] {
        tap.read(delay, &mut self.input);
        for (s, w) in self.input.iter_mut().zip(&self.window) {
            *s *= *w;
        }
        if self
            .fft
            .process_with_scratch(&mut self.input, &mut self.spectrum, &mut self.scratch)
            .is_err()
        {
            return &self.bytes;
        }
        let scale = 1.0 / FFT_SIZE as f32;
        for k in 0..FFT_SIZE / 2 {
            let mag = self.spectrum[k].norm() * scale;
            let v = SMOOTHING * self.smoothed[k] + (1.0 - SMOOTHING) * mag;
            self.smoothed[k] = if v.is_finite() { v } else { 0.0 };
            let db = 20.0 * self.smoothed[k].max(1e-12).log10();
            let b = (255.0 / (MAX_DB - MIN_DB)) * (db - MIN_DB);
            self.bytes[k] = b.clamp(0.0, 255.0) as u8;
        }
        &self.bytes
    }

    /// 旧版 JS の描画前処理（対数周波数 20 Hz〜16 kHz・帯域重み・3 回平滑化）。
    /// `out[i]` は 0〜約1.5 の振幅。Kotlin 側で「高さ×0.25」を掛けて上下対称に描く。
    pub fn curve(&mut self, tap: &Tap, delay: u64, sample_rate: u32, out: &mut [f32; POINTS]) {
        let sr = sample_rate.max(1) as f32;
        let bytes = self.byte_frequency_data(tap, delay).to_vec();
        let bins = bytes.len();
        let (ia, je) = (20f32.ln(), 16_000f32.ln());
        for (j, o) in out.iter_mut().enumerate() {
            let t = j as f32 / (POINTS - 1) as f32;
            let f = (ia + (je - ia) * t).exp();
            let bin = (f / (sr / FFT_SIZE as f32)).floor() as usize;
            let mut w = if bin < bins { bytes[bin] as f32 } else { 0.0 };
            const GATE: f32 = 10.0;
            w = if w < GATE {
                0.0
            } else {
                ((w - GATE) / (255.0 - GATE)).powi(2)
            };
            let mut q = 1.0;
            if f < 60.0 {
                q = ((f - 20.0) / 40.0).max(0.1);
            }
            if (200.0..=4000.0).contains(&f) {
                q += (1.2 - (f - 1000.0).abs() / 2000.0).max(0.0) * 0.6;
            }
            if f > 6000.0 {
                q *= 1.3;
            }
            *o = w * q;
        }
        for _ in 0..3 {
            for k in 1..POINTS - 1 {
                out[k] = (out[k - 1] + out[k] + out[k + 1]) / 3.0;
            }
        }
    }
}
