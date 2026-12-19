//! PastelWave コア（Rust）。Kotlin からは `com.pastelwave.app.Native` 経由で呼ぶ。

// JNI のエントリポイントは安全な extern 関数として公開する必要がある
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod engine;
pub mod library;
pub mod playlist;
pub mod spectrum;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

use jni::objects::{JClass, JFloatArray, JString};
use jni::sys::{jboolean, jdouble, jfloatArray, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use engine::Engine;
use library::Library;
use playlist::Removed;
use spectrum::{Analyzer, POINTS};

pub struct Core {
    pub engine: Engine,
    pub library: Mutex<Library>,
    pub analyzer: Mutex<Analyzer>,
    render_buf: Mutex<Vec<f32>>,
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}

impl Core {
    pub fn new() -> Self {
        Self {
            engine: Engine::new(),
            library: Mutex::new(Library::default()),
            analyzer: Mutex::new(Analyzer::new()),
            render_buf: Mutex::new(Vec::new()),
        }
    }

    pub fn spectrum(&self, delay_frames: u64, out: &mut [f32; POINTS]) {
        let mut a = self.analyzer.lock().unwrap_or_else(|p| p.into_inner());
        a.curve(
            &self.engine.tap,
            delay_frames,
            self.engine.sample_rate(),
            out,
        );
    }
}

// ---------------------------------------------------------------- JNI

fn core<'a>(h: jlong) -> Option<&'a Core> {
    if h == 0 {
        None
    } else {
        // SAFETY: h は nativeCreate が返した Box<Core> のポインタで、nativeDestroy まで有効。
        Some(unsafe { &*(h as *const Core) })
    }
}

fn guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        log::error!("Rust panic を JNI 境界で捕捉");
        default
    })
}

fn jstr(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}

fn new_jstr(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn b(v: bool) -> jboolean {
    if v {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

macro_rules! jfn {
    ($name:ident ( $($arg:ident : $ty:ty),* ) -> $ret:ty , $default:expr, $body:expr) => {
        #[no_mangle]
        #[allow(unused_mut, unused_variables, non_snake_case)]
        pub extern "system" fn $name(mut env: JNIEnv, _cls: JClass, $($arg: $ty),*) -> $ret {
            guard($default, || { let env = &mut env; $body(env) })
        }
    };
}

jfn!(Java_com_pastelwave_app_Native_create() -> jlong, 0, |_env: &mut JNIEnv| {
    #[cfg(target_os = "android")]
    android_logger::init_once(android_logger::Config::default().with_tag("PastelWaveCore").with_max_level(log::LevelFilter::Info));
    Box::into_raw(Box::new(Core::new())) as jlong
});

jfn!(Java_com_pastelwave_app_Native_destroy(h: jlong) -> (), (), |_env: &mut JNIEnv| {
    if h != 0 {
        // SAFETY: create で確保したものを一度だけ解放（Kotlin 側で再生スレッド停止後に呼ぶ）
        drop(unsafe { Box::from_raw(h as *mut Core) });
    }
});

// ---- プレイリスト

jfn!(Java_com_pastelwave_app_Native_playlistJson(h: jlong) -> jstring, std::ptr::null_mut(), |env: &mut JNIEnv| {
    let s = core(h).map(|c| c.library.lock().unwrap().active().to_json()).unwrap_or_default();
    new_jstr(env, &s)
});

// ---- ライブラリ（複数プレイリスト）

// 保存用の完全な JSON
jfn!(Java_com_pastelwave_app_Native_libraryExport(h: jlong) -> jstring, std::ptr::null_mut(), |env: &mut JNIEnv| {
    let s = core(h).map(|c| c.library.lock().unwrap().to_json()).unwrap_or_default();
    new_jstr(env, &s)
});

// 新旧どちらの保存形式も受け付ける
jfn!(Java_com_pastelwave_app_Native_libraryRestore(h: jlong, json: JString) -> (), (), |env: &mut JNIEnv| {
    let s = jstr(env, &json);
    if let Some(c) = core(h) {
        *c.library.lock().unwrap() = Library::from_json(&s);
    }
});

// {"active":n,"playlists":[{"id","name","count"}]}
jfn!(Java_com_pastelwave_app_Native_librarySummary(h: jlong) -> jstring, std::ptr::null_mut(), |env: &mut JNIEnv| {
    let s = core(h).map(|c| c.library.lock().unwrap().summary_json()).unwrap_or_default();
    new_jstr(env, &s)
});

jfn!(Java_com_pastelwave_app_Native_libraryCreate(h: jlong, name: JString) -> jint, -1, |env: &mut JNIEnv| {
    let n = jstr(env, &name);
    core(h).map_or(-1, |c| c.library.lock().unwrap().create(&n) as jint)
});

jfn!(Java_com_pastelwave_app_Native_libraryRename(h: jlong, index: jint, name: JString) -> jboolean, JNI_FALSE, |env: &mut JNIEnv| {
    let n = jstr(env, &name);
    b(index >= 0 && core(h).is_some_and(|c| c.library.lock().unwrap().rename(index as usize, &n)))
});

jfn!(Java_com_pastelwave_app_Native_libraryDelete(h: jlong, index: jint) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(index >= 0 && core(h).is_some_and(|c| c.library.lock().unwrap().delete(index as usize)))
});

jfn!(Java_com_pastelwave_app_Native_librarySwitch(h: jlong, index: jint) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(index >= 0 && core(h).is_some_and(|c| c.library.lock().unwrap().switch_to(index as usize)))
});

jfn!(Java_com_pastelwave_app_Native_libraryMove(h: jlong, from: jint, to: jint) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(from >= 0 && to >= 0 && core(h).is_some_and(|c| c.library.lock().unwrap().move_playlist(from as usize, to as usize)))
});

jfn!(Java_com_pastelwave_app_Native_playlistMove(h: jlong, from: jint, to: jint) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(from >= 0 && to >= 0 && core(h).is_some_and(|c| c.library.lock().unwrap().active_mut().move_track(from as usize, to as usize)))
});

jfn!(Java_com_pastelwave_app_Native_libraryUsesUri(h: jlong, uri: JString) -> jboolean, JNI_FALSE, |env: &mut JNIEnv| {
    let u = jstr(env, &uri);
    b(core(h).is_some_and(|c| c.library.lock().unwrap().uses_uri(&u)))
});

jfn!(Java_com_pastelwave_app_Native_playlistAdd(h: jlong, title: JString, uri: JString) -> jstring, std::ptr::null_mut(), |env: &mut JNIEnv| {
    let (t, u) = (jstr(env, &title), jstr(env, &uri));
    let id = core(h).map(|c| c.library.lock().unwrap().active_mut().add(&t, &u)).unwrap_or_default();
    new_jstr(env, &id)
});

// -1: 見つからない / 0: 他の曲を削除 / 1: 再生中の曲を削除
jfn!(Java_com_pastelwave_app_Native_playlistRemove(h: jlong, id: JString) -> jint, -1, |env: &mut JNIEnv| {
    let id = jstr(env, &id);
    match core(h).map(|c| c.library.lock().unwrap().active_mut().remove(&id)) {
        Some(Removed::Other) => 0,
        Some(Removed::Current) => 1,
        _ => -1,
    }
});

jfn!(Java_com_pastelwave_app_Native_playlistSelect(h: jlong, i: jint) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(core(h).is_some_and(|c| c.library.lock().unwrap().active_mut().select(i)))
});

jfn!(Java_com_pastelwave_app_Native_playlistNext(h: jlong) -> jint, -1, |_env: &mut JNIEnv| {
    core(h).map_or(-1, |c| c.library.lock().unwrap().active_mut().next())
});

jfn!(Java_com_pastelwave_app_Native_playlistPrev(h: jlong) -> jint, -1, |_env: &mut JNIEnv| {
    core(h).map_or(-1, |c| c.library.lock().unwrap().active_mut().prev())
});

jfn!(Java_com_pastelwave_app_Native_playlistCurrent(h: jlong) -> jint, -1, |_env: &mut JNIEnv| {
    core(h).map_or(-1, |c| c.library.lock().unwrap().active().current)
});

// ---- エンジン

// fd の所有権は Rust に移る（Kotlin 側は ParcelFileDescriptor.detachFd() で渡す）
jfn!(Java_com_pastelwave_app_Native_load(h: jlong, fd: jint, ext: JString, flush: jboolean) -> jboolean, JNI_FALSE, |env: &mut JNIEnv| {
    let ext = jstr(env, &ext);
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        if fd < 0 {
            return JNI_FALSE;
        }
        // SAFETY: detach 済みの fd を一度だけ所有する
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        match core(h) {
            Some(c) => match c.engine.load(file, Some(&ext), flush != JNI_FALSE) {
                Ok(()) => {
                    c.analyzer.lock().unwrap().reset();
                    JNI_TRUE
                }
                Err(e) => {
                    log::warn!("load: {e}");
                    JNI_FALSE
                }
            },
            None => JNI_FALSE,
        }
    }
    #[cfg(not(unix))]
    { JNI_FALSE }
});

jfn!(Java_com_pastelwave_app_Native_unload(h: jlong) -> (), (), |_env: &mut JNIEnv| {
    if let Some(c) = core(h) { c.engine.unload() }
});

jfn!(Java_com_pastelwave_app_Native_play(h: jlong) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(core(h).is_some_and(|c| c.engine.play()))
});

jfn!(Java_com_pastelwave_app_Native_pause(h: jlong) -> (), (), |_env: &mut JNIEnv| {
    if let Some(c) = core(h) { c.engine.pause() }
});

jfn!(Java_com_pastelwave_app_Native_seek(h: jlong, secs: jdouble) -> (), (), |_env: &mut JNIEnv| {
    if let Some(c) = core(h) { c.engine.seek(secs) }
});

// 0 空 / 1 停止 / 2 再生 / 3 フェードアウト中 / 4 終端
jfn!(Java_com_pastelwave_app_Native_state(h: jlong) -> jint, 0, |_env: &mut JNIEnv| {
    core(h).map_or(0, |c| c.engine.state() as jint)
});

jfn!(Java_com_pastelwave_app_Native_position(h: jlong) -> jdouble, 0.0, |_env: &mut JNIEnv| {
    core(h).map_or(0.0, |c| c.engine.position_secs())
});

jfn!(Java_com_pastelwave_app_Native_duration(h: jlong) -> jdouble, 0.0, |_env: &mut JNIEnv| {
    core(h).map_or(0.0, |c| c.engine.duration_secs())
});

jfn!(Java_com_pastelwave_app_Native_sampleRate(h: jlong) -> jint, 44100, |_env: &mut JNIEnv| {
    core(h).map_or(44100, |c| c.engine.sample_rate() as jint)
});

// buf はインターリーブ済みステレオ。戻り値はフレーム数。
jfn!(Java_com_pastelwave_app_Native_render(h: jlong, buf: jfloatArray) -> jint, 0, |env: &mut JNIEnv| {
    let Some(c) = core(h) else { return 0 };
    // SAFETY: Kotlin から渡された float[] をラップするだけ
    let arr = unsafe { JFloatArray::from_raw(buf) };
    let len = env.get_array_length(&arr).unwrap_or(0).max(0) as usize;
    let mut tmp = c.render_buf.lock().unwrap();
    tmp.resize(len, 0.0);
    let n = c.engine.render(&mut tmp[..]);
    if n > 0 && env.set_float_array_region(&arr, 0, &tmp[..2 * n]).is_err() {
        return 0;
    }
    n as jint
});

jfn!(Java_com_pastelwave_app_Native_takeFlush(h: jlong) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(core(h).is_some_and(|c| c.engine.take_flush()))
});

jfn!(Java_com_pastelwave_app_Native_takeEnded(h: jlong) -> jboolean, JNI_FALSE, |_env: &mut JNIEnv| {
    b(core(h).is_some_and(|c| c.engine.take_ended()))
});

// out は長さ 181 の float[]。delayFrames は AudioTrack に溜まっている未再生フレーム数。
jfn!(Java_com_pastelwave_app_Native_spectrum(h: jlong, out: jfloatArray, delay_frames: jint) -> (), (), |env: &mut JNIEnv| {
    let Some(c) = core(h) else { return };
    // SAFETY: 同上
    let arr = unsafe { JFloatArray::from_raw(out) };
    let mut pts = [0f32; POINTS];
    c.spectrum(delay_frames.max(0) as u64, &mut pts);
    let _ = env.set_float_array_region(&arr, 0, &pts);
});
