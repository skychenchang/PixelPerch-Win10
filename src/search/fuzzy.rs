//! Fuzzy matching shared by quick search and the Apps tab: subsequence
//! matches with a gap penalty, plus one-edit tolerance for longer queries.
//! Lower scores are better; `None` means no match.

/// Scores a subsequence match (query chars in order) with penalties for gaps.
/// Queries shorter than three characters are left to exact/prefix matching
/// so tiny fragments do not match half the machine.
pub fn score(name: &str, query: &str) -> Option<u32> {
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let query: Vec<char> = query.trim().to_lowercase().chars().collect();
    if query.is_empty() {
        return None;
    }
    if query.len() >= 3 {
        let word_start = |i: usize| i == 0 || !name[i - 1].is_alphanumeric();
        let mut pos = 0usize;
        let mut last: Option<usize> = None;
        let mut gaps = 0u32;
        let mut boundary_ok = true;
        let mut matched = 0usize;
        for &qc in &query {
            // Prefer a letter at a word start or right after the last one;
            // a plain letter later in the word is only the fallback.
            let mut best = None;
            let mut plain = None;
            for i in pos..name.len() {
                if name[i] == qc {
                    let contiguous = last.is_some_and(|l| i == l + 1);
                    if contiguous || word_start(i) {
                        best = Some(i);
                        break;
                    }
                    if plain.is_none() {
                        plain = Some(i);
                    }
                }
            }
            let Some(i) = best.or(plain) else { break };
            let contiguous = last.is_some_and(|l| i == l + 1);
            if let Some(l) = last
                && i > l + 1
            {
                gaps += (i - l - 1) as u32;
            }
            if !contiguous && !word_start(i) {
                boundary_ok = false;
            }
            last = Some(i);
            pos = i + 1;
            matched += 1;
        }
        // Either every letter starts a word / touches the last, or the
        // letters are packed tightly; loose subsequences match too much.
        if matched == query.len() && (boundary_ok || gaps <= query.len() as u32) {
            let extra = (name.len() as u32).saturating_sub(query.len() as u32);
            return Some(60 + gaps * 3 + extra.min(100));
        }
    }
    // One typo in a longer query, against the whole name or one word of it.
    // Shorter queries are left to the exact/prefix rules: "note" should not
    // match "not".
    if query.len() >= 5 {
        let q: String = query.iter().collect();
        let n: String = name.iter().collect();
        if one_edit_at_most(&n, &q) {
            return Some(220);
        }
        for word in n.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
            if one_edit_at_most(word, &q) {
                return Some(230);
            }
        }
    }
    None
}

fn one_edit_at_most(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let (short, long) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    let mut i = 0usize;
    let mut j = 0usize;
    let mut edits = 0u8;
    while i < short.len() && j < long.len() {
        if short[i] == long[j] {
            i += 1;
            j += 1;
        } else {
            edits += 1;
            if edits > 1 {
                return false;
            }
            if short.len() == long.len() {
                i += 1;
                j += 1;
            } else {
                j += 1;
            }
        }
    }
    edits + (long.len() - j) as u8 <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequences_match_with_better_scores_for_tighter_matches() {
        assert!(score("Google Chrome", "chrom").is_some());
        assert!(score("Visual Studio Code", "vscod").is_some());
        assert!(score("Visual Studio Code", "visual").is_some());
        assert!(score("Notepad", "notpd").is_some());
        assert!(score("Notepad", "xyz").is_none());
        assert!(score("Notepad", "di").is_none());
        assert!(score("Notepad", "").is_none());
        assert!(score("Google Chrome", "chrome") < score("Google Chrome", "crm"));
        assert!(score("Notifications", "note").is_none());
        assert!(score("do not disturb", "note").is_none());
        assert!(score("focus", "note").is_none());
    }

    #[test]
    fn one_typo_is_tolerated_for_longer_queries() {
        assert!(score("Google Chrome", "chromw").is_some());
        assert!(score("Calculator", "calculater").is_some());
        assert!(score("Notepad", "notepads").is_some());
        assert!(score("Notepad", "zzzz").is_none());
    }
}
