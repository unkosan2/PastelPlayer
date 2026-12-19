//! プレイリスト。旧版は blob URL だったため再起動で消えていた → JSON で永続化できる形に。

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Track {
    pub id: String,
    pub title: String,
    /// content:// URI（Kotlin 側で永続権限を取得済み）
    pub uri: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Playlist {
    pub tracks: Vec<Track>,
    /// -1 = 未選択
    pub current: i32,
}

impl Default for Playlist {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            current: -1,
        }
    }
}

/// `remove` の結果
#[derive(Debug, PartialEq, Eq)]
pub enum Removed {
    NotFound,
    Other,
    /// 再生中の曲を消した（current は次の曲を指す／空なら -1）
    Current,
}

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn new_id() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("{:x}{:x}", t, COUNTER.fetch_add(1, Ordering::Relaxed))
}

#[allow(clippy::should_implement_trait)]
impl Playlist {
    pub fn from_json(s: &str) -> Self {
        let mut p: Playlist = serde_json::from_str(s).unwrap_or_default();
        if p.current >= p.tracks.len() as i32 || p.current < -1 {
            p.current = if p.tracks.is_empty() { -1 } else { 0 };
        }
        p
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{\"tracks\":[],\"current\":-1}".into())
    }

    pub fn add(&mut self, title: &str, uri: &str) -> String {
        let id = new_id();
        self.tracks.push(Track {
            id: id.clone(),
            title: strip_ext(title),
            uri: uri.into(),
        });
        if self.current < 0 {
            self.current = 0;
        }
        id
    }

    pub fn remove(&mut self, id: &str) -> Removed {
        let Some(idx) = self.tracks.iter().position(|t| t.id == id) else {
            return Removed::NotFound;
        };
        self.tracks.remove(idx);
        let idx = idx as i32;
        if idx < self.current {
            self.current -= 1;
            Removed::Other
        } else if idx == self.current {
            self.current = if self.tracks.is_empty() {
                -1
            } else {
                idx.min(self.tracks.len() as i32 - 1)
            };
            Removed::Current
        } else {
            Removed::Other
        }
    }

    pub fn select(&mut self, i: i32) -> bool {
        if i >= 0 && (i as usize) < self.tracks.len() {
            self.current = i;
            true
        } else {
            false
        }
    }

    /// 末尾の次は先頭へ（1 曲だけなら同じ曲＝リピート）
    pub fn next(&mut self) -> i32 {
        if self.tracks.is_empty() {
            return -1;
        }
        self.current = (self.current.max(-1) + 1).rem_euclid(self.tracks.len() as i32);
        self.current
    }

    pub fn prev(&mut self) -> i32 {
        if self.tracks.is_empty() {
            return -1;
        }
        self.current = (self.current - 1).rem_euclid(self.tracks.len() as i32);
        self.current
    }

    /// 曲を from から to へ移動（再生中の曲の番号も追従）
    pub fn move_track(&mut self, from: usize, to: usize) -> bool {
        let n = self.tracks.len();
        if from >= n || to >= n {
            return false;
        }
        if from == to {
            return true;
        }
        let t = self.tracks.remove(from);
        self.tracks.insert(to, t);
        self.current = moved_index(self.current, from, to);
        true
    }

    pub fn current_track(&self) -> Option<&Track> {
        usize::try_from(self.current)
            .ok()
            .and_then(|i| self.tracks.get(i))
    }
}

/// 要素を from → to へ動かした時に、`cur` 番目の要素が移る先
pub fn moved_index(cur: i32, from: usize, to: usize) -> i32 {
    let (f, t) = (from as i32, to as i32);
    if cur < 0 {
        cur
    } else if cur == f {
        t
    } else if f < cur && cur <= t {
        cur - 1
    } else if t <= cur && cur < f {
        cur + 1
    } else {
        cur
    }
}

fn strip_ext(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && !name[i + 1..].contains(['/', ' ']) => name[..i].to_string(),
        _ => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_select_next_prev() {
        let mut p = Playlist::default();
        assert_eq!(p.current, -1);
        p.add("a.mp3", "u1");
        assert_eq!(p.current, 0);
        assert_eq!(p.tracks[0].title, "a");
        p.add("b.flac", "u2");
        p.add("c", "u3");
        assert_eq!(p.next(), 1);
        assert_eq!(p.next(), 2);
        assert_eq!(p.next(), 0);
        assert_eq!(p.prev(), 2);
        assert!(!p.select(3));
        assert!(p.select(1));
    }

    #[test]
    fn single_track_repeats() {
        let mut p = Playlist::default();
        p.add("only.mp3", "u");
        assert_eq!(p.next(), 0);
        assert_eq!(p.prev(), 0);
    }

    #[test]
    fn remove_adjusts_index() {
        let mut p = Playlist::default();
        let a = p.add("a", "1");
        let b = p.add("b", "2");
        let c = p.add("c", "3");
        p.select(2);
        assert_eq!(p.remove(&a), Removed::Other);
        assert_eq!(p.current, 1);
        assert_eq!(p.current_track().unwrap().id, c);
        assert_eq!(p.remove(&c), Removed::Current);
        assert_eq!(p.current, 0);
        assert_eq!(p.current_track().unwrap().id, b);
        assert_eq!(p.remove(&b), Removed::Current);
        assert_eq!(p.current, -1);
        assert_eq!(p.remove("zzz"), Removed::NotFound);
    }

    #[test]
    fn move_keeps_current_track() {
        let mut p = Playlist::default();
        for n in ["a", "b", "c", "d"] {
            p.add(n, n);
        }
        p.select(1); // b
        assert!(p.move_track(1, 3));
        assert_eq!(titles(&p), "acdb");
        assert_eq!(p.current_track().unwrap().title, "b");
        assert!(p.move_track(0, 2)); // a を後ろへ（b より前）
        assert_eq!(titles(&p), "cdab");
        assert_eq!(p.current_track().unwrap().title, "b");
        assert!(p.move_track(3, 0)); // b を先頭へ
        assert_eq!(titles(&p), "bcda");
        assert_eq!(p.current, 0);
        assert!(p.move_track(2, 1)); // 再生中と無関係
        assert_eq!(p.current, 0);
        assert!(!p.move_track(0, 9));
    }

    fn titles(p: &Playlist) -> String {
        p.tracks.iter().map(|t| t.title.as_str()).collect()
    }

    #[test]
    fn json_roundtrip_and_repair() {
        let mut p = Playlist::default();
        p.add("x.ogg", "content://x");
        let j = p.to_json();
        let q = Playlist::from_json(&j);
        assert_eq!(q.tracks, p.tracks);
        let broken = Playlist::from_json("{\"tracks\":[],\"current\":5}");
        assert_eq!(broken.current, -1);
        assert_eq!(Playlist::from_json("garbage").tracks.len(), 0);
    }
}
