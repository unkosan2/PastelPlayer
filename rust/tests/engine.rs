use std::fs::File;

use pastelwave_core::engine::*;
use pastelwave_core::spectrum::POINTS;
use pastelwave_core::Core;

fn fixture(name: &str) -> File {
    File::open(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn render_secs(e: &Engine, secs: f64) -> Vec<f32> {
    let frames = (secs * e.sample_rate() as f64) as usize;
    let mut out = Vec::new();
    let mut buf = vec![0f32; 2048];
    while out.len() / 2 < frames {
        let n = e.render(&mut buf);
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..2 * n]);
    }
    out
}

fn peak(s: &[f32]) -> f32 {
    s.iter().fold(0f32, |m, v| m.max(v.abs()))
}

#[test]
fn decodes_all_formats() {
    for f in [
        "tone.mp3",
        "tone.m4a",
        "tone.ogg",
        "tone.flac",
        "tone.wav",
        "mono48k.wav",
    ] {
        let e = Engine::new();
        let ext = f.rsplit('.').next();
        e.load(fixture(f), ext, true)
            .unwrap_or_else(|err| panic!("{f}: {err}"));
        assert_eq!(e.state(), STATE_PAUSED, "{f}");
        assert!(e.play());
        let s = render_secs(&e, 1.5);
        let want = if f == "mono48k.wav" { 0.95 } else { 1.4 };
        assert!(
            s.len() / 2 >= (want * e.sample_rate() as f64) as usize,
            "{f}: 短すぎる {}",
            s.len()
        );
        // フェードイン後は十分な音量（ffmpeg の sine は振幅 1/8、ステレオ化で −3 dB ≈ 0.088）
        assert!(peak(&s[s.len() - 4000..]) > 0.07, "{f}: 無音");
        if f == "mono48k.wav" {
            assert_eq!(e.sample_rate(), 48_000);
            assert!(
                (e.duration_secs() - 1.0).abs() < 0.02,
                "{f} dur {}",
                e.duration_secs()
            );
        } else {
            assert_eq!(e.sample_rate(), 44_100, "{f}");
            let d = e.duration_secs();
            assert!(d == 0.0 || (d - 3.0).abs() < 0.1, "{f} dur {d}");
        }
    }
}

#[test]
fn fade_in_ramps() {
    let e = Engine::new();
    e.load(fixture("tone.wav"), Some("wav"), true).unwrap();
    e.play();
    let s = render_secs(&e, 1.0);
    let early = peak(&s[..2 * 441]); // 最初の 10 ms
    let late = peak(&s[s.len() - 2 * 441..]);
    assert!(early < 0.02, "early {early}");
    assert!(late > 0.085, "late {late}");
}

#[test]
fn pause_fades_then_stops() {
    let e = Engine::new();
    e.load(fixture("tone.wav"), Some("wav"), true).unwrap();
    e.play();
    render_secs(&e, 1.0);
    e.pause();
    assert_eq!(e.state(), STATE_FADING_OUT);
    let s = render_secs(&e, 2.0);
    let n = s.len() / 2;
    assert!((n as f64 / 44100.0 - 0.5).abs() < 0.05, "fade length {n}");
    assert_eq!(e.state(), STATE_PAUSED);
    let mut buf = [0f32; 512];
    assert_eq!(e.render(&mut buf), 0);
}

/// 一時停止のフェードが滑らかであること：単調に下がり、1 サンプルあたりの段差が小さく、
/// 始まりと終わりで急な傾きがない（raised cosine）。
#[test]
fn pause_fade_is_smooth() {
    let e = Engine::new();
    e.load(fixture("tone.wav"), Some("wav"), true).unwrap();
    e.play();
    render_secs(&e, 1.5);
    e.pause();
    let s = render_secs(&e, 1.0);
    let n = s.len() / 2;
    // 10 ms ごとのピークを包絡線とみなす
    let win = 441;
    let env: Vec<f32> = (0..n / win)
        .map(|i| peak(&s[2 * i * win..2 * (i + 1) * win]))
        .collect();
    let top = env[0];
    assert!(top > 0.08, "fade must start at full level, got {top}");
    // 単調減少（1 窓ぶんの揺らぎは許す）
    for w in env.windows(2) {
        assert!(w[1] <= w[0] + 0.004, "not monotonic: {} -> {}", w[0], w[1]);
    }
    // 始まりはゆっくり（最初の 50 ms で 10% 以上は落ちない）
    assert!(env[4] > top * 0.9, "starts too abruptly: {} vs {top}", env[4]);
    // 中間（0.25 秒時点）はおよそ半分
    let mid = env[25];
    assert!((0.35..0.65).contains(&(mid / top)), "mid ratio {}", mid / top);
    // 終わりはゆっくりゼロへ（最後の 50 ms でも top の 10% 未満）
    let last = env[env.len() - 1];
    assert!(last < top * 0.02 || env.len() < 50, "tail {last}");
    assert!(env[44] < top * 0.1, "end not near zero: {}", env[44]);
    assert_eq!(e.state(), STATE_PAUSED);
}

/// フェードアウト途中で再開しても、音量が飛ばない（段差が出ない）。
#[test]
fn resume_mid_fade_is_continuous() {
    let e = Engine::new();
    e.load(fixture("tone.wav"), Some("wav"), true).unwrap();
    e.play();
    render_secs(&e, 1.5);
    e.pause();
    let before = render_secs(&e, 0.25);
    e.play();
    let after = render_secs(&e, 0.25);
    let b = peak(&before[before.len() - 2 * 441..]);
    let a = peak(&after[..2 * 441]);
    assert!((a - b).abs() < 0.02, "level jumped: {b} -> {a}");
}

/// 旧版のバグ：一時停止直後（0.5 秒以内）に再生すると、遅れて pause() が走り止まっていた。
#[test]
fn resume_during_fade_out_keeps_playing() {
    let e = Engine::new();
    e.load(fixture("tone.wav"), Some("wav"), true).unwrap();
    e.play();
    render_secs(&e, 1.0);
    e.pause();
    render_secs(&e, 0.2);
    assert!(e.play());
    assert_eq!(e.state(), STATE_PLAYING);
    let s = render_secs(&e, 1.0);
    assert_eq!(e.state(), STATE_PLAYING);
    assert!(peak(&s[s.len() - 4000..]) > 0.085);
}

#[test]
fn seek_and_position() {
    for f in ["tone.wav", "tone.mp3", "tone.flac", "tone.m4a", "tone.ogg"] {
        let e = Engine::new();
        e.load(fixture(f), f.rsplit('.').next(), true).unwrap();
        e.play();
        render_secs(&e, 0.3);
        e.seek(2.0);
        assert!(e.take_flush());
        assert!(
            (e.position_secs() - 2.0).abs() < 0.05,
            "{f}: pos {}",
            e.position_secs()
        );
        let s = render_secs(&e, 5.0); // 終端まで
        let got = s.len() as f64 / 2.0 / 44100.0;
        assert!((got - 1.0).abs() < 0.1, "{f}: 残り {got}");
        assert_eq!(e.state(), STATE_ENDED, "{f}");
        assert!(e.take_ended());
        assert!(!e.take_ended());
        // 終端から play すると頭から
        assert!(e.play());
        assert!(e.position_secs() < 0.05, "{f}");
    }
}

#[test]
fn seek_past_end_is_clamped() {
    let e = Engine::new();
    e.load(fixture("tone.flac"), Some("flac"), true).unwrap();
    e.seek(999.0);
    assert!(e.position_secs() <= 3.0);
    e.seek(-5.0);
    assert!(e.position_secs() < 0.01);
}

#[test]
fn garbage_is_rejected() {
    let path = std::env::temp_dir().join("pw_garbage.bin");
    std::fs::write(&path, b"this is not audio at all, just text").unwrap();
    let e = Engine::new();
    assert!(e
        .load(File::open(&path).unwrap(), Some("mp3"), true)
        .is_err());
    assert_eq!(e.state(), STATE_EMPTY);
    assert!(!e.play());
}

#[test]
fn spectrum_peaks_at_1khz() {
    let c = Core::new();
    c.engine
        .load(fixture("tone.wav"), Some("wav"), true)
        .unwrap();
    c.engine.play();
    render_secs(&c.engine, 1.5);
    let mut pts = [0f32; POINTS];
    for _ in 0..30 {
        c.spectrum(0, &mut pts); // 平滑化が落ち着くまで
    }
    let (imax, vmax) = pts
        .iter()
        .enumerate()
        .fold((0, 0f32), |a, (i, &v)| if v > a.1 { (i, v) } else { a });
    let f = (20f32.ln() + (16000f32.ln() - 20f32.ln()) * imax as f32 / 180.0).exp();
    assert!(vmax > 0.05, "peak {vmax}");
    assert!((f / 1000.0 - 1.0).abs() < 0.15, "peak at {f} Hz");
    assert!(pts[0] < vmax * 0.05 && pts[180] < vmax * 0.05);

    // 無音（未再生）なら平坦
    let c2 = Core::new();
    let mut z = [1f32; POINTS];
    c2.spectrum(0, &mut z);
    assert!(z.iter().all(|&v| v == 0.0));
}

#[test]
fn gapless_load_keeps_output_buffer() {
    let e = Engine::new();
    e.load(fixture("tone.wav"), Some("wav"), true).unwrap();
    assert!(e.take_flush());
    e.play();
    render_secs(&e, 0.5);
    e.load(fixture("tone.flac"), Some("flac"), false).unwrap();
    assert!(!e.take_flush(), "自動送りでは前曲の末尾を捨てない");
    e.load(fixture("tone.mp3"), Some("mp3"), true).unwrap();
    assert!(e.take_flush());
}

/// content:// URI 由来で拡張子ヒントが無い・間違っていても中身で判別できること
#[test]
fn wrong_or_missing_extension_hint() {
    for (f, hint) in [
        ("tone.mp3", "wav"),
        ("tone.flac", ""),
        ("tone.ogg", "document%3A123"),
        ("tone.m4a", "mp3"),
    ] {
        let e = Engine::new();
        e.load(fixture(f), Some(hint), true)
            .unwrap_or_else(|err| panic!("{f} hint={hint}: {err}"));
        e.play();
        assert!(peak(&render_secs(&e, 1.2)) > 0.05, "{f}");
    }
}
