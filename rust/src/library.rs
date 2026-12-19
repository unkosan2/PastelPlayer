//! 複数プレイリストの管理（作成・名前変更・削除・切り替え）。
//! 保存形式は JSON。旧形式（プレイリスト 1 個だけの JSON）も読み込める。

use serde::{Deserialize, Serialize};

use crate::playlist::Playlist;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NamedPlaylist {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub list: Playlist,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Library {
    pub playlists: Vec<NamedPlaylist>,
    pub active: usize,
}

pub const DEFAULT_NAME: &str = "Playlist";

fn new_id() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("pl{t:x}")
}

impl Default for Library {
    fn default() -> Self {
        Self {
            playlists: vec![NamedPlaylist {
                id: new_id(),
                name: DEFAULT_NAME.into(),
                list: Playlist::default(),
            }],
            active: 0,
        }
    }
}

#[derive(Serialize)]
struct Summary<'a> {
    id: &'a str,
    name: &'a str,
    count: usize,
}

#[derive(Serialize)]
struct LibrarySummary<'a> {
    active: usize,
    playlists: Vec<Summary<'a>>,
}

fn clean_name(name: &str) -> Option<String> {
    let n = name.trim();
    if n.is_empty() {
        None
    } else {
        Some(n.chars().take(60).collect())
    }
}

impl Library {
    /// 新形式・旧形式（{"tracks":[...],"current":n}）どちらも受け付ける。壊れていれば空の初期状態。
    pub fn from_json(s: &str) -> Self {
        if let Ok(mut lib) = serde_json::from_str::<Library>(s) {
            if lib.playlists.is_empty() {
                return Self::default();
            }
            for p in &mut lib.playlists {
                p.list = Playlist::from_json(&serde_json::to_string(&p.list).unwrap_or_default());
            }
            lib.active = lib.active.min(lib.playlists.len() - 1);
            return lib;
        }
        let legacy = Playlist::from_json(s);
        let mut lib = Self::default();
        lib.playlists[0].list = legacy;
        lib
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// 一覧表示用（曲の中身は含めない）
    pub fn summary_json(&self) -> String {
        let s = LibrarySummary {
            active: self.active,
            playlists: self
                .playlists
                .iter()
                .map(|p| Summary {
                    id: &p.id,
                    name: &p.name,
                    count: p.list.tracks.len(),
                })
                .collect(),
        };
        serde_json::to_string(&s).unwrap_or_default()
    }

    pub fn active(&self) -> &Playlist {
        &self.playlists[self.active].list
    }

    pub fn active_mut(&mut self) -> &mut Playlist {
        &mut self.playlists[self.active].list
    }

    /// 作成してその番号を返す（切り替えはしない）
    pub fn create(&mut self, name: &str) -> usize {
        let name = clean_name(name)
            .unwrap_or_else(|| format!("{} {}", DEFAULT_NAME, self.playlists.len() + 1));
        self.playlists.push(NamedPlaylist {
            id: new_id(),
            name,
            list: Playlist::default(),
        });
        self.playlists.len() - 1
    }

    pub fn rename(&mut self, index: usize, name: &str) -> bool {
        match (self.playlists.get_mut(index), clean_name(name)) {
            (Some(p), Some(n)) => {
                p.name = n;
                true
            }
            _ => false,
        }
    }

    pub fn switch_to(&mut self, index: usize) -> bool {
        if index < self.playlists.len() {
            self.active = index;
            true
        } else {
            false
        }
    }

    /// 削除。最後の 1 つは消せない（false）。
    pub fn delete(&mut self, index: usize) -> bool {
        if self.playlists.len() <= 1 || index >= self.playlists.len() {
            return false;
        }
        self.playlists.remove(index);
        if index < self.active || self.active >= self.playlists.len() {
            self.active = self.active.saturating_sub(1);
        }
        true
    }

    /// プレイリストの並べ替え（選択中のものは追従）
    pub fn move_playlist(&mut self, from: usize, to: usize) -> bool {
        let n = self.playlists.len();
        if from >= n || to >= n {
            return false;
        }
        let p = self.playlists.remove(from);
        self.playlists.insert(to, p);
        self.active = crate::playlist::moved_index(self.active as i32, from, to) as usize;
        true
    }

    /// その URI がどこかのプレイリストでまだ使われているか（権限の解放判定用）
    pub fn uses_uri(&self, uri: &str) -> bool {
        self.playlists
            .iter()
            .any(|p| p.list.tracks.iter().any(|t| t.uri == uri))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_json() {
        let mut old = Playlist::default();
        old.add("a.mp3", "content://a");
        old.add("b.mp3", "content://b");
        old.select(1);
        let lib = Library::from_json(&old.to_json());
        assert_eq!(lib.playlists.len(), 1);
        assert_eq!(lib.playlists[0].name, DEFAULT_NAME);
        assert_eq!(lib.active().tracks.len(), 2);
        assert_eq!(lib.active().current, 1);
    }

    #[test]
    fn roundtrip_and_garbage() {
        let mut lib = Library::default();
        lib.active_mut().add("x.flac", "u1");
        let i = lib.create("  Work  ");
        assert_eq!(lib.playlists[i].name, "Work");
        lib.switch_to(i);
        lib.active_mut().add("y.ogg", "u2");
        let back = Library::from_json(&lib.to_json());
        assert_eq!(back.active, 1);
        assert_eq!(back.playlists[1].list.tracks[0].uri, "u2");
        assert_eq!(back.playlists[0].list.tracks[0].uri, "u1");
        assert_eq!(Library::from_json("nope").playlists.len(), 1);
        assert_eq!(
            Library::from_json("{\"playlists\":[],\"active\":3}")
                .playlists
                .len(),
            1
        );
    }

    #[test]
    fn create_rename_delete_switch() {
        let mut lib = Library::default();
        assert!(!lib.delete(0), "最後の 1 つは消せない");
        let a = lib.create("");
        assert_eq!(lib.playlists[a].name, "Playlist 2");
        let b = lib.create("Chill");
        assert!(lib.rename(b, "Night"));
        assert!(!lib.rename(b, "   "));
        assert!(!lib.rename(9, "x"));
        assert!(lib.switch_to(2));
        assert!(!lib.switch_to(3));
        // アクティブより前を削除 → 番号がずれる
        assert!(lib.delete(0));
        assert_eq!(lib.active, 1);
        assert_eq!(lib.playlists[lib.active].name, "Night");
        // アクティブ自身を削除 → 隣へ
        assert!(lib.delete(1));
        assert_eq!(lib.active, 0);
        assert_eq!(lib.playlists.len(), 1);
    }

    #[test]
    fn move_playlist_keeps_active() {
        let mut lib = Library::default();
        lib.create("B");
        lib.create("C");
        lib.switch_to(0);
        assert!(lib.move_playlist(0, 2));
        assert_eq!(lib.playlists[2].name, DEFAULT_NAME);
        assert_eq!(lib.active, 2);
        assert!(lib.move_playlist(0, 1)); // B と C の入れ替え
        assert_eq!(lib.active, 2);
        assert!(!lib.move_playlist(5, 0));
    }

    #[test]
    fn summary_and_uri_usage() {
        let mut lib = Library::default();
        lib.active_mut().add("a", "u1");
        let i = lib.create("Two");
        lib.playlists[i].list.add("b", "u1");
        assert!(lib.uses_uri("u1"));
        assert!(!lib.uses_uri("u9"));
        let s = lib.summary_json();
        assert!(
            s.contains("\"count\":1") && s.contains("\"name\":\"Two\""),
            "{s}"
        );
    }
}
