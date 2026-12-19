//! Lyrics kept on disk between runs, so a song already looked up shows its
//! lines at once and works offline. A miss (no source had synced lyrics) is
//! kept for a week; a network failure is never kept.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::lyrics::{LyricLine, TrackQuery};
use crate::log;

/// A week, in seconds: how long "no lyrics" is trusted.
const MISS_TTL_SECS: u64 = 7 * 24 * 60 * 60;
/// Limits of one cache file and of one answer.
const MAX_BYTES: usize = 1024 * 1024;
const MAX_LINES: usize = 5000;
/// Files kept in the folder; the oldest go first.
const MAX_FILES: usize = 200;

#[derive(Serialize, Deserialize)]
struct Saved {
    /// Unix seconds when this was written.
    at: u64,
    /// All sources answered and none had synced lyrics.
    none: bool,
    lines: Vec<(u32, String)>,
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The file name for a track: FNV-1a of `title|artist|duration seconds`.
pub fn cache_key(title: &str, artist: &str, duration_ms: u64) -> String {
    let key = format!("{}|{}|{}", normalize(title), normalize(artist), duration_ms / 1000);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

pub struct LyricsCache {
    dir: PathBuf,
}

impl LyricsCache {
    pub fn open(dir: PathBuf) -> LyricsCache {
        LyricsCache { dir }
    }

    pub fn default_dir() -> PathBuf {
        crate::config::data_dir().join("lyrics")
    }

    fn path(&self, q: &TrackQuery) -> PathBuf {
        self.dir.join(format!("{}.json", cache_key(&q.key.0, &q.key.1, q.duration_ms)))
    }

    /// The cached lines, `Some(vec![])` when the miss is still trusted, and
    /// `None` when there is nothing usable and a lookup is due.
    pub fn load(&self, q: &TrackQuery, now: u64) -> Option<Vec<LyricLine>> {
        let path = self.path(q);
        let meta = std::fs::metadata(&path).ok()?;
        if meta.len() > MAX_BYTES as u64 {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let saved: Saved = serde_json::from_slice(&bytes).ok()?;
        if saved.none {
            return (now.saturating_sub(saved.at) <= MISS_TTL_SECS).then(Vec::new);
        }
        let lines: Vec<LyricLine> = saved.lines.into_iter().take(MAX_LINES).map(|(at_ms, text)| LyricLine { at_ms, text }).collect();
        (!lines.is_empty()).then_some(lines)
    }

    pub fn save(&self, q: &TrackQuery, lines: &[LyricLine], now: u64) {
        if lines.is_empty() {
            return;
        }
        let mut saved = Saved {
            at: now,
            none: false,
            lines: lines.iter().take(MAX_LINES).map(|l| (l.at_ms, l.text.clone())).collect(),
        };
        let mut bytes = serde_json::to_vec(&saved).unwrap_or_default();
        // An unusually large answer is cut to fit rather than refused whole.
        while bytes.len() > MAX_BYTES && saved.lines.len() > 1 {
            saved.lines.truncate(saved.lines.len() / 2);
            bytes = serde_json::to_vec(&saved).unwrap_or_default();
        }
        if bytes.len() > MAX_BYTES {
            return;
        }
        self.write(&self.path(q), bytes);
    }

    /// Remembers that all sources answered and none had synced lyrics.
    pub fn save_none(&self, q: &TrackQuery, now: u64) {
        let saved = Saved { at: now, none: true, lines: Vec::new() };
        if let Ok(bytes) = serde_json::to_vec(&saved) {
            self.write(&self.path(q), bytes);
        }
    }

    fn write(&self, path: &Path, bytes: Vec<u8>) {
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            log::debug(&format!("lyrics cache folder: {e}"));
            return;
        }
        if !path.exists() {
            self.prune();
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let done = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
        if let Err(e) = done {
            log::debug(&format!("writing lyrics cache: {e}"));
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// Keeps the folder bounded: removes the oldest files past `MAX_FILES`.
    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        let mut files: Vec<(SystemTime, PathBuf)> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| {
                let modified = e.metadata().ok()?.modified().ok()?;
                Some((modified, e.path()))
            })
            .collect();
        if files.len() <= MAX_FILES {
            return;
        }
        files.sort_by_key(|(t, _)| *t);
        let remove = files.len() - MAX_FILES + 20;
        for (_, path) in files.into_iter().take(remove) {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(title: &str, artist: &str, duration_ms: u64) -> TrackQuery {
        TrackQuery { key: (title.into(), artist.into()), album: String::new(), duration_ms }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pixelperch-lyrics-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_key_ignores_case_and_spacing_and_rounds_the_length_to_seconds() {
        assert_eq!(cache_key("Song", "Artist", 200_100), cache_key("  song ", "ARTIST", 200_900));
        assert_ne!(cache_key("Song", "Artist", 200_000), cache_key("Song", "Artist", 201_000));
        assert_eq!(cache_key("歌", "手", 1).len(), 16);
    }

    #[test]
    fn lines_come_back_and_a_miss_expires_after_a_week() {
        let dir = temp_dir("roundtrip");
        let cache = LyricsCache::open(dir.clone());
        let t = q("Song", "Artist", 180_000);
        let lines = vec![LyricLine { at_ms: 1000, text: "one".into() }, LyricLine { at_ms: 2000, text: "two".into() }];
        cache.save(&t, &lines, 100);
        assert_eq!(cache.load(&t, 100), Some(lines));

        let m = q("Other", "Artist", 180_000);
        cache.save_none(&m, 100);
        assert_eq!(cache.load(&m, 100), Some(Vec::new()));
        assert_eq!(cache.load(&m, 100 + MISS_TTL_SECS), Some(Vec::new()), "still within the week");
        assert_eq!(cache.load(&m, 101 + MISS_TTL_SECS), None, "expired: look again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_or_oversized_file_is_a_miss_and_lines_are_capped() {
        let dir = temp_dir("broken");
        let cache = LyricsCache::open(dir.clone());
        let t = q("Song", "Artist", 1);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(cache.path(&t), b"{not json").unwrap();
        assert_eq!(cache.load(&t, 0), None);
        let many: Vec<LyricLine> = (0..MAX_LINES + 100).map(|i| LyricLine { at_ms: i as u32, text: "x".into() }).collect();
        cache.save(&t, &many, 1);
        assert_eq!(cache.load(&t, 1).unwrap().len(), MAX_LINES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_folder_stays_bounded() {
        let dir = temp_dir("prune");
        let cache = LyricsCache::open(dir.clone());
        for i in 0..MAX_FILES + 5 {
            cache.save(&q(&format!("Song {i}"), "A", 1000), &[LyricLine { at_ms: 0, text: "x".into() }], 1);
        }
        let count = std::fs::read_dir(&dir).unwrap().count();
        assert!(count <= MAX_FILES, "{count} files");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
