//! How often things were opened from Search, kept in a small file, so what
//! the user uses most ranks a little higher.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::Target;
use crate::kept;
use crate::log;

/// Entries kept; the least used go first.
const MOST: usize = 300;
/// How much one use lifts a result, and how much all of them together may.
const EACH: u32 = 2;
const LIFT_MAX: u32 = 8;

/// A result as it is kept: a stable key for what it opens.
pub fn key_of(t: &Target) -> Option<String> {
    match t {
        Target::App(id) => Some(format!("app:{id}")),
        Target::Page(address) => Some(format!("page:{address}")),
        Target::File(path) => Some(format!("file:{path}")),
        Target::Web(_) | Target::Answer(_) | Target::Window(_) => None,
    }
}

/// The same key for a launcher app's target (a path or `shell:AppsFolder\<id>`).
pub fn key_for_launcher(target: &str) -> String {
    match target.strip_prefix("shell:AppsFolder\\") {
        Some(id) => format!("app:{id}"),
        None => format!("file:{target}"),
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    counts: Vec<(String, u32)>,
}

#[derive(Default)]
pub struct Usage {
    counts: HashMap<String, u32>,
    file: Option<PathBuf>,
}

impl Usage {
    /// A missing or unreadable file is an empty table.
    pub fn load(file: PathBuf) -> Usage {
        let saved: Saved = kept::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut u = Usage { counts: HashMap::new(), file: Some(file) };
        for (k, n) in saved.counts.into_iter().take(MOST) {
            if n > 0 {
                u.counts.insert(k, n);
            }
        }
        u
    }

    pub fn is_loaded(&self) -> bool {
        self.file.is_some()
    }

    /// How much a result's score is lowered: one use lifts it a little, and
    /// many lift it at most `LIFT_MAX`, never below 1 (an exact match stays 0).
    pub fn lift(&self, target: &Target) -> u32 {
        let Some(key) = key_of(target) else { return 0 };
        let n = self.counts.get(&key).copied().unwrap_or(0);
        (n * EACH).min(LIFT_MAX)
    }

    pub fn lift_key(&self, key: &str) -> u32 {
        (self.counts.get(key).copied().unwrap_or(0) * EACH).min(LIFT_MAX)
    }

    /// The score with the lift applied, kept above zero for a non-exact match.
    pub fn adjust(&self, score: u32, target: &Target) -> u32 {
        if score == 0 {
            0
        } else {
            score.saturating_sub(self.lift(target)).max(1)
        }
    }

    pub fn bump(&mut self, target: &Target) {
        let Some(key) = key_of(target) else { return };
        self.bump_key(&key);
    }

    /// Counts one more use of `key` and keeps the table.
    pub fn bump_key(&mut self, key: &str) {
        let n = self.counts.entry(key.to_string()).or_default();
        *n = n.saturating_add(1);
        self.trim();
        if let Err(e) = self.save() {
            log::debug(&format!("keeping search usage failed: {e}"));
        }
    }

    fn trim(&mut self) {
        if self.counts.len() <= MOST {
            return;
        }
        let mut all: Vec<(String, u32)> = self.counts.drain().collect();
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        all.truncate(MOST);
        self.counts = all.into_iter().collect();
    }

    fn save(&self) -> io::Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut counts: Vec<(String, u32)> = self.counts.iter().map(|(k, n)| (k.clone(), *n)).collect();
        counts.sort_by(|a, b| a.0.cmp(&b.0));
        kept::write(file, serde_json::to_vec(&Saved { counts }).map_err(io::Error::other)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str) -> Target {
        Target::App(id.into())
    }

    #[test]
    fn frequent_results_are_lifted_a_little_and_exact_matches_stay_first() {
        let mut u = Usage::default();
        let t = app("notepad");
        assert_eq!(u.adjust(10, &t), 10);
        for _ in 0..10 {
            u.bump(&t);
        }
        assert_eq!(u.lift(&t), LIFT_MAX);
        assert_eq!(u.adjust(10, &t), 2);
        assert_eq!(u.adjust(0, &t), 0);
        assert_eq!(u.adjust(1, &t), 1);
        assert_eq!(u.adjust(10, &app("other")), 10);
    }

    #[test]
    fn launcher_targets_share_the_same_keys() {
        assert_eq!(key_for_launcher("shell:AppsFolder\\Mozilla.Firefox"), "app:Mozilla.Firefox");
        assert_eq!(key_for_launcher("C:\\Windows\\notepad.exe"), "file:C:\\Windows\\notepad.exe");
        assert_eq!(key_of(&Target::App("Mozilla.Firefox".into())).as_deref(), Some("app:Mozilla.Firefox"));
        assert_eq!(key_of(&Target::Web("x".into())), None);
    }

    #[test]
    fn counts_are_kept_and_the_table_stays_bounded() {
        let file = kept::test_file("search-usage");
        let _ = std::fs::remove_file(&file);
        let mut u = Usage::load(file.clone());
        u.bump(&app("a"));
        u.bump(&app("a"));
        u.bump(&app("b"));
        let back = Usage::load(file.clone());
        assert_eq!(back.lift(&app("a")), 4);
        assert_eq!(back.lift(&app("b")), 2);
        for i in 0..MOST + 20 {
            u.bump(&app(&format!("x{i}")));
        }
        assert!(u.counts.len() <= MOST);
        let _ = std::fs::remove_file(&file);
    }
}
