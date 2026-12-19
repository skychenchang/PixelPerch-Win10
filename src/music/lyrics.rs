//! Synced lyrics from a small local cache, then NetEase, QQ Music and
//! LRCLIB (opt-in: `[music] lyrics = true`, only while a song plays).

#[derive(Clone, Debug, PartialEq)]
pub struct LyricLine {
    pub at_ms: u32,
    pub text: String,
}

use std::sync::mpsc;
use std::time::Duration;

use serde_json::Value;

use super::lyrics_cache::{LyricsCache, unix_now};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::net::{Net, url_encode};

/// A search hit must be this close to the track length to count.
const DURATION_SLACK_MS: u64 = 3_000;
/// Limits of an answer kept or shown.
const MAX_LINES: usize = 5000;
const MAX_LINE_CHARS: usize = 500;
/// A whole lookup gives up after this long; a timed-out one is not cached.
const LOOKUP_TIMEOUT_MS: u64 = 15_000;

/// Parses "[mm:ss]" / "[mm:ss.xx]" / "[mm:ss.xxx]" stamps (several per line
/// allowed). Lines without a valid stamp, like "[ar:...]", are ignored.
pub fn parse_lrc(s: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    let mut offset = 0i32;
    for raw in s.strip_prefix('\u{feff}').unwrap_or(s).lines() {
        if let Some(value) = raw.trim().strip_prefix("[offset:").and_then(|s| s.strip_suffix(']')) {
            if let Ok(ms) = value.trim().parse() {
                offset = ms;
            }
            continue;
        }
        let mut rest = raw;
        let mut stamps = Vec::new();
        while let Some(after) = rest.trim_start().strip_prefix('[') {
            let Some(end) = after.find(']') else { break };
            match parse_stamp(&after[..end]) {
                Some(ms) => stamps.push(ms),
                None => break,
            }
            rest = &after[end + 1..];
        }
        let text = rest.trim();
        out.extend(stamps.into_iter().map(|at_ms| LyricLine { at_ms, text: text.to_string() }));
    }
    out.sort_by_key(|l| l.at_ms);
    // Positive LRC offsets bring the text forward. Sort before clamping at zero.
    if offset != 0 {
        for line in &mut out {
            line.at_ms = (i64::from(line.at_ms) - i64::from(offset)).clamp(0, i64::from(u32::MAX)) as u32;
        }
    }
    out
}

fn parse_stamp(t: &str) -> Option<u32> {
    let (mm, rest) = t.split_once(':')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(mm.trim()) || rest.ends_with('.') {
        return None;
    }
    let mm: u32 = mm.trim().parse().ok()?;
    let (ss, frac) = rest.split_once('.').unwrap_or((rest, ""));
    if !digits(ss) {
        return None;
    }
    let ss: u32 = ss.parse().ok()?;
    if ss >= 60 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let frac_ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<u32>().ok()? * 100,
        2 => frac.parse::<u32>().ok()? * 10,
        _ => frac[..3].parse::<u32>().ok()?,
    };
    let ms = u64::from(mm) * 60_000 + u64::from(ss) * 1000 + u64::from(frac_ms);
    u32::try_from(ms).ok()
}

/// The line being sung at `pos_ms`: the last one that has started.
pub fn current_line(lines: &[LyricLine], pos_ms: u64) -> Option<usize> {
    let n = lines.partition_point(|l| l.at_ms as u64 <= pos_ms);
    n.checked_sub(1)
}

/// What we know about a track when asking for its lyrics.
pub struct TrackQuery {
    pub key: (String, String),
    pub album: String,
    pub duration_ms: u64,
}

/// Fetches synced lyrics once in the background and sends
/// `AppEvent::Lyrics` (empty lines when there are none or on any error).
pub fn fetch(tx: EventSender, q: TrackQuery) {
    crate::net::spawn("lyrics", move || {
        let now = unix_now();
        let cache = LyricsCache::open(LyricsCache::default_dir());
        if let Some(lines) = cache.load(&q, now) {
            tx.send(AppEvent::Lyrics { key: q.key, lines });
            return;
        }
        let lines = match timed_lookup(&q) {
            Lookup::Found(lines) => {
                let lines = cap_lines(lines);
                cache.save(&q, &lines, now);
                lines
            }
            Lookup::Empty => {
                cache.save_none(&q, now);
                Vec::new()
            }
            Lookup::Unavailable => Vec::new(),
        };
        tx.send(AppEvent::Lyrics { key: q.key, lines });
    });
}

fn cap_lines(mut lines: Vec<LyricLine>) -> Vec<LyricLine> {
    lines.truncate(MAX_LINES);
    for line in &mut lines {
        if line.text.chars().count() > MAX_LINE_CHARS {
            line.text = line.text.chars().take(MAX_LINE_CHARS).collect();
        }
    }
    lines
}

#[derive(Debug, PartialEq)]
enum Attempt {
    Found(Vec<LyricLine>),
    /// The service answered and had no synced lyrics.
    None,
    /// Network or protocol trouble: not evidence of "no lyrics".
    Failed,
}

enum Lookup {
    Found(Vec<LyricLine>),
    /// Every source answered and none had synced lyrics.
    Empty,
    /// Some source could not be asked: do not remember a miss.
    Unavailable,
}

fn timed_lookup(q: &TrackQuery) -> Lookup {
    let (tx, rx) = mpsc::channel();
    let q2 = TrackQuery { key: q.key.clone(), album: q.album.clone(), duration_ms: q.duration_ms };
    crate::net::spawn("lyrics-net", move || {
        let _ = tx.send(lookup(&q2));
    });
    rx.recv_timeout(Duration::from_millis(LOOKUP_TIMEOUT_MS)).unwrap_or(Lookup::Unavailable)
}

fn lookup(q: &TrackQuery) -> Lookup {
    let net = match Net::new() {
        Ok(n) => n,
        Err(e) => {
            log::debug(&format!("lyrics network unavailable: {e}"));
            return Lookup::Unavailable;
        }
    };
    let mut failed = false;
    for attempt in [netease(&net, q), qq(&net, q), lrclib(&net, q)] {
        match attempt {
            Attempt::Found(lines) => return Lookup::Found(lines),
            Attempt::None => {}
            Attempt::Failed => failed = true,
        }
    }
    if failed { Lookup::Unavailable } else { Lookup::Empty }
}

/// A search hit from either Chinese service.
struct Cand {
    id: String,
    title: String,
    artists: Vec<String>,
    duration_ms: u64,
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'))
}

/// Drops bracketed parts (version notes, features) and everything that is
/// not a letter or digit, for comparing titles and names.
fn norm_match(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in strip_noise(s).chars() {
        match c {
            '(' | '[' | '（' | '【' => depth += 1,
            ')' | ']' | '）' | '】' if depth > 0 => depth -= 1,
            _ if depth == 0 && c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out
}

fn title_score(query: &str, cand: &str) -> Option<u32> {
    let (a, b) = (norm_match(query), norm_match(cand));
    if a.is_empty() || b.is_empty() {
        return None;
    }
    // A romanized title is not the same song as a Chinese one (and back).
    if has_cjk(&a) != has_cjk(&b) {
        return None;
    }
    if a == b {
        return Some(0);
    }
    let shorter = a.chars().count().min(b.chars().count());
    if shorter >= 2 && (a.contains(&b) || b.contains(&a)) {
        return Some(10);
    }
    None
}

const COLLAB_WORDS: [&str; 8] = ["feat", "ft", "featuring", "with", "and", "x", "vs", "the"];

fn artist_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| !w.is_empty() && !COLLAB_WORDS.contains(&w.as_str()))
        .collect()
}

/// Collaborations pass when any name on either side matches.
fn artists_score(query: &str, cands: &[String]) -> Option<u32> {
    let qs = artist_tokens(query);
    if qs.is_empty() {
        return Some(10);
    }
    let joined = cands.join(" ");
    let cs = artist_tokens(&joined);
    if cs.is_empty() {
        return Some(10);
    }
    let mut best: Option<u32> = None;
    for qa in &qs {
        for ca in &cs {
            let m = if qa == ca {
                Some(0)
            } else if qa.chars().count() >= 2 && ca.contains(qa.as_str()) {
                Some(4)
            } else if ca.chars().count() >= 2 && qa.contains(ca.as_str()) {
                Some(6)
            } else {
                None
            };
            if let Some(m) = m {
                best = Some(best.map_or(m, |b: u32| b.min(m)));
            }
        }
    }
    best
}

fn duration_ok(query_ms: u64, cand_ms: u64) -> bool {
    query_ms == 0 || cand_ms == 0 || query_ms.abs_diff(cand_ms) <= DURATION_SLACK_MS
}

fn best_index(q: &TrackQuery, cands: &[Cand]) -> Option<usize> {
    let mut best: Option<(u32, usize)> = None;
    for (i, c) in cands.iter().enumerate() {
        let Some(ts) = title_score(&q.key.0, &c.title) else { continue };
        let Some(a) = artists_score(&q.key.1, &c.artists) else { continue };
        if !duration_ok(q.duration_ms, c.duration_ms) {
            continue;
        }
        let close = if q.duration_ms > 0 && c.duration_ms > 0 {
            (q.duration_ms.abs_diff(c.duration_ms) / 500).min(20) as u32
        } else {
            10
        };
        let score = ts + a + close;
        if best.map_or(true, |(b, _)| score < b) {
            best = Some((score, i));
        }
    }
    best.map(|(_, i)| i)
}

fn netease_cands(v: &Value) -> Vec<Cand> {
    let Some(list) = v.pointer("/result/songs").or_else(|| v.get("songs")).and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|s| {
            let id = s.get("id")?.as_u64()?.to_string();
            let title = s.get("name")?.as_str()?.to_string();
            let artists = s
                .get("artists")
                .or_else(|| s.get("ar"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.get("name").and_then(Value::as_str)).map(str::to_string).collect())
                .unwrap_or_default();
            let duration_ms = s.get("duration").or_else(|| s.get("dt")).and_then(Value::as_u64).unwrap_or(0);
            Some(Cand { id, title, artists, duration_ms })
        })
        .collect()
}

const NETEASE_HEADERS: [(&str, &str); 1] = [("Referer", "https://music.163.com/")];

fn netease(net: &Net, q: &TrackQuery) -> Attempt {
    let text = format!("{} {}", q.key.0, q.key.1);
    let url = format!("https://music.163.com/api/search/get/web?s={}&type=1&limit=30&offset=0", url_encode(text.trim()));
    let v = match net.json_with(&url, &NETEASE_HEADERS) {
        Ok(Some(v)) => v,
        _ => return Attempt::Failed,
    };
    let cands = netease_cands(&v);
    let Some(i) = best_index(q, &cands) else { return Attempt::None };
    let lyric_url = format!("https://music.163.com/api/song/lyric?id={}&lv=1&kv=1&tv=-1", cands[i].id);
    let lv = match net.json_with(&lyric_url, &NETEASE_HEADERS) {
        Ok(Some(v)) => v,
        _ => return Attempt::Failed,
    };
    let raw = lv.pointer("/lrc/lyric").and_then(Value::as_str).unwrap_or("");
    let lines = parse_lrc(raw);
    if lines.is_empty() { Attempt::None } else { Attempt::Found(cap_lines(lines)) }
}

fn qq_cands(v: &Value) -> Vec<Cand> {
    let Some(list) = v.pointer("/data/song/list").and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter_map(|s| {
            let id = s.get("songmid").or_else(|| s.get("mid"))?.as_str()?.to_string();
            let title = s.get("title").or_else(|| s.get("songname")).or_else(|| s.get("name"))?.as_str()?.to_string();
            let artists = s
                .get("singer")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.get("name").and_then(Value::as_str)).map(str::to_string).collect())
                .unwrap_or_default();
            let raw = s.get("interval").or_else(|| s.get("duration")).and_then(Value::as_u64).unwrap_or(0);
            // `interval` is seconds; an older answer may give milliseconds.
            let duration_ms = if raw > 0 && raw < 10_000 { raw * 1000 } else { raw };
            Some(Cand { id, title, artists, duration_ms })
        })
        .collect()
}

const QQ_HEADERS: [(&str, &str); 1] = [("Referer", "https://y.qq.com/")];

fn qq(net: &Net, q: &TrackQuery) -> Attempt {
    let text = format!("{} {}", q.key.0, q.key.1);
    let url = format!(
        "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?w={}&format=json&p=1&n=30&cr=1&new_json=1&t=0",
        url_encode(text.trim())
    );
    let v = match net.json_with(&url, &QQ_HEADERS) {
        Ok(Some(v)) => v,
        _ => return Attempt::Failed,
    };
    let cands = qq_cands(&v);
    let Some(i) = best_index(q, &cands) else { return Attempt::None };
    let lyric_url = format!(
        "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1",
        url_encode(&cands[i].id)
    );
    let lv = match net.json_with(&lyric_url, &QQ_HEADERS) {
        Ok(Some(v)) => v,
        _ => return Attempt::Failed,
    };
    let raw = lv.get("lyric").and_then(Value::as_str).unwrap_or("");
    let lines = parse_lrc(&decode_entities(raw));
    if lines.is_empty() { Attempt::None } else { Attempt::Found(cap_lines(lines)) }
}

/// QQ Music answers with HTML entities (`&#58;`, `&apos;`, ...).
fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(j) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let ent = &after[..j];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" | "#x27" => Some('\''),
            "nbsp" => Some(' '),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &after[j + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn synced(v: &Value) -> Option<Vec<LyricLine>> {
    let lines = parse_lrc(v.get("syncedLyrics")?.as_str()?);
    (!lines.is_empty()).then_some(lines)
}

/// Words that mark a bracketed part of a video title as noise, as in
/// "(Official Video)" or "[Lyrics]".
const TITLE_NOISE: [&str; 6] = ["official", "video", "audio", "lyric", "visuali", "remaster"];

fn strip_noise(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(['(', '[']) {
        let close = if rest.as_bytes()[i] == b'(' { ')' } else { ']' };
        let Some(j) = rest[i..].find(close) else { break };
        let inner = rest[i + 1..i + j].to_lowercase();
        out.push_str(&rest[..i]);
        let short = inner.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "hd" | "4k" | "mv"));
        if !short && !TITLE_NOISE.iter().any(|w| inner.contains(w)) {
            out.push_str(&rest[i..=i + j]);
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Song and artist from a video-style title: "Artist - Song (Official
/// Video)" by channel "ArtistVEVO" becomes ("Song", "Artist"). Used for a
/// second search when the plain title and artist find nothing.
pub fn clean_terms(title: &str, artist: &str) -> (String, String) {
    let mut t = strip_noise(title);
    if let Some((left, _)) = t.split_once(" | ") {
        t = left.trim().to_string();
    }
    let mut a = artist.trim().trim_end_matches(" - Topic").to_string();
    if a.len() > 4 && a.to_ascii_lowercase().ends_with("vevo") {
        a.truncate(a.len() - 4);
        a = a.trim().to_string();
    }
    if let Some((left, right)) = [" - ", " – ", " — "].iter()
        .filter_map(|sep| t.split_once(sep))
        .min_by_key(|(left, _)| left.len())
    {
        a = left.trim().to_string();
        t = right.trim().to_string();
    }
    (t, a)
}

fn lrclib_search(net: &Net, title: &str, artist: &str, duration_ms: u64) -> Attempt {
    let url = format!("https://lrclib.net/api/search?artist_name={}&track_name={}", url_encode(artist), url_encode(title));
    let v = match net.json(&url) {
        Ok(Some(v)) => v,
        _ => return Attempt::Failed,
    };
    let Value::Array(hits) = v else { return Attempt::None };
    let close = |h: &&Value| {
        let d = h.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0) * 1000.0;
        duration_ms == 0 || (d - duration_ms as f64).abs() <= DURATION_SLACK_MS as f64
    };
    match hits.iter().filter(close).find_map(synced) {
        Some(lines) => Attempt::Found(cap_lines(lines)),
        None => Attempt::None,
    }
}

fn lrclib(net: &Net, q: &TrackQuery) -> Attempt {
    let (title, artist) = (&q.key.0, &q.key.1);
    let base = "https://lrclib.net/api";
    let exact = format!(
        "{base}/get?artist_name={}&track_name={}&album_name={}&duration={}",
        url_encode(artist),
        url_encode(title),
        url_encode(&q.album),
        q.duration_ms / 1000
    );
    let mut failed = false;
    match net.json(&exact) {
        Ok(Some(v)) => {
            if let Some(lines) = synced(&v) {
                return Attempt::Found(cap_lines(lines));
            }
        }
        // Not found is an answer; a request error is not.
        Ok(None) => {}
        Err(_) => failed = true,
    }
    match lrclib_search(net, title, artist, q.duration_ms) {
        Attempt::Found(lines) => return Attempt::Found(lines),
        Attempt::Failed => failed = true,
        Attempt::None => {}
    }
    let (t, a) = clean_terms(title, artist);
    if (t.as_str(), a.as_str()) != (title.as_str(), artist.as_str()) && !t.is_empty() {
        match lrclib_search(net, &t, &a, q.duration_ms) {
            Attempt::Found(lines) => return Attempt::Found(lines),
            Attempt::Failed => failed = true,
            Attempt::None => {}
        }
    }
    if failed { Attempt::Failed } else { Attempt::None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_cleans_titles_checks_artists_and_duration() {
        let q = TrackQuery { key: ("Song (Live)".into(), "A & B".into()), album: String::new(), duration_ms: 200_000 };
        let cands = [
            Cand { id: "1".into(), title: "Song (Live)".into(), artists: vec!["A".into()], duration_ms: 201_000 },
            Cand { id: "2".into(), title: "Other".into(), artists: vec!["A".into()], duration_ms: 200_000 },
            Cand { id: "3".into(), title: "Song".into(), artists: vec!["C".into()], duration_ms: 200_000 },
            Cand { id: "4".into(), title: "Song".into(), artists: vec!["A".into()], duration_ms: 230_000 },
        ];
        assert_eq!(best_index(&q, &cands), Some(0), "collaboration on one side still matches, length close");
        // Too far off in length.
        let far = [Cand { id: "4".into(), title: "Song".into(), artists: vec!["A".into()], duration_ms: 230_000 }];
        assert_eq!(best_index(&q, &far), None);
        // Romanized title is not the same song as a Chinese title.
        let cn = TrackQuery { key: ("晴天".into(), "周杰伦".into()), album: String::new(), duration_ms: 0 };
        let roman = [Cand { id: "5".into(), title: "Qing Tian".into(), artists: vec!["Jay Chou".into()], duration_ms: 0 }];
        assert_eq!(best_index(&cn, &roman), None);
        let real = [Cand { id: "6".into(), title: "晴天".into(), artists: vec!["周杰伦".into()], duration_ms: 0 }];
        assert_eq!(best_index(&cn, &real), Some(0));
    }

    #[test]
    fn service_answers_are_read_and_qq_entities_decoded() {
        let v: Value = serde_json::from_str(
            r#"{"result":{"songs":[{"id":123,"name":"晴天","artists":[{"name":"周杰伦"}],"duration":269000}]}}"#,
        )
        .unwrap();
        let c = netease_cands(&v);
        assert_eq!((c[0].id.as_str(), c[0].title.as_str(), c[0].duration_ms), ("123", "晴天", 269_000));
        let v: Value = serde_json::from_str(
            r#"{"data":{"song":{"list":[{"songmid":"abc","songname":"晴天","singer":[{"name":"周杰伦"}],"interval":269}]}}}"#,
        )
        .unwrap();
        let c = qq_cands(&v);
        assert_eq!((c[0].id.as_str(), c[0].title.as_str(), c[0].duration_ms), ("abc", "晴天", 269_000));
        assert_eq!(decode_entities("[00&#58;01.00]A &amp; B &apos;x&apos;"), "[00:01.00]A & B 'x'");
        assert_eq!(decode_entities("&#x4e2d; &#20013; &unknown;"), "中 中 &unknown;");
    }

    #[test]
    fn answers_are_capped() {
        let many: Vec<LyricLine> = (0..MAX_LINES + 10).map(|i| l(i as u32, "x")).collect();
        assert_eq!(cap_lines(many).len(), MAX_LINES);
        let long = cap_lines(vec![l(0, &"a".repeat(MAX_LINE_CHARS + 5))]);
        assert_eq!(long[0].text.chars().count(), MAX_LINE_CHARS);
    }

    #[test]
    fn video_titles_are_cleaned_into_song_and_artist() {
        let c = |t: &str, a: &str| clean_terms(t, a);
        assert_eq!(c("Ariana Grande - 7 rings (Official Video)", "ArianaGrandeVevo"), ("7 rings".into(), "Ariana Grande".into()));
        assert_eq!(c("Blinding Lights [Official Audio]", "The Weeknd - Topic"), ("Blinding Lights".into(), "The Weeknd".into()));
        assert_eq!(c("Dark Romance | Playlist", "Beautii"), ("Dark Romance".into(), "Beautii".into()));
        assert_eq!(c("Yesterday", "The Beatles"), ("Yesterday".into(), "The Beatles".into()));
    }

    fn l(at_ms: u32, text: &str) -> LyricLine {
        LyricLine { at_ms, text: text.into() }
    }

    #[test]
    fn parses_multiple_stamps_per_line() {
        let v = parse_lrc("[00:12.50][01:02]Chorus\n[00:05.1] Verse one ");
        assert_eq!(v, [l(5_100, "Verse one"), l(12_500, "Chorus"), l(62_000, "Chorus")]);
    }

    #[test]
    fn ignores_metadata_tags() {
        let v = parse_lrc("[ar:Someone]\n[ti:Song]\n[length: 03:20]\n[00:01.00]Hi\nno stamp here");
        assert_eq!(v, [l(1_000, "Hi")]);
    }

    #[test]
    fn stamps_outside_the_timeline_do_not_wrap_to_the_start() {
        let v = parse_lrc("[71582:47.295]last\n[71582:47.296]overflow\n[00:01]first");
        assert_eq!(v, [l(1_000, "first"), l(u32::MAX, "last")]);
        assert_eq!(parse_stamp("4294967295:59"), None);
    }

    #[test]
    fn three_digit_fractions_are_milliseconds() {
        assert_eq!(parse_lrc("[00:01.250]x"), [l(1_250, "x")]);
    }

    #[test]
    fn current_line_before_first_is_none() {
        let v = [l(5_000, "a"), l(9_000, "b")];
        assert_eq!(current_line(&v, 4_999), None);
        assert_eq!(current_line(&[], 10), None);
    }

    #[test]
    fn current_line_picks_last_started() {
        let v = [l(5_000, "a"), l(9_000, "b"), l(12_000, "c")];
        assert_eq!(current_line(&v, 5_000), Some(0));
        assert_eq!(current_line(&v, 11_999), Some(1));
        assert_eq!(current_line(&v, 99_000), Some(2));
    }

    #[test]
    fn a_bom_does_not_hide_the_first_line() {
        let lines = parse_lrc("\u{feff}[00:01]one\r\n[00:02]two");
        assert_eq!(lines, [l(1000, "one"), l(2000, "two")]);
    }

    #[test]
    fn repeated_stamps_with_spaces_share_the_same_text() {
        let lines = parse_lrc("[00:07] \t[00:03] Chorus\n[00:09] [Outro]");
        assert_eq!(lines, [l(3000, "Chorus"), l(7000, "Chorus"), l(9000, "[Outro]")]);
    }

    #[test]
    fn only_digits_make_up_a_timestamp() {
        for bad in ["+1:02", "01:+2", "1:02.", "1:2.3x", "01:60", "01:12.３"] {
            assert_eq!(parse_stamp(bad), None, "{bad}");
        }
        assert_eq!(parse_stamp("1:02.3456"), Some(62_345));
    }

    #[test]
    fn an_offset_applies_to_the_whole_track_even_after_the_first_verse() {
        assert_eq!(parse_lrc("[00:01]one\n[offset:+250]\n[00:02]two"), [l(750, "one"), l(1750, "two")]);
        assert_eq!(parse_lrc("[offset:-500]\n[00:01]one"), [l(1500, "one")]);
        assert_eq!(parse_lrc("[offset:bad]\n[00:01]one"), [l(1000, "one")]);
        assert_eq!(parse_lrc("[offset:1500]\n[00:01]one"), [l(0, "one")]);
    }

    #[test]
    fn the_last_line_at_zero_wins_after_an_offset() {
        let lines = parse_lrc("[offset:2000]\n[00:02]b\n[00:01]a\n[00:03]c");
        assert_eq!(current_line(&lines, 0), Some(1));
        assert_eq!(lines[1].text, "b");
        assert_eq!(current_line(&lines, 1000), Some(2));
        assert_eq!(current_line(&lines, 999), Some(1));
        assert_eq!(parse_lrc("[offset:-1]\n[71582:47.295]x"), [l(u32::MAX, "x")]);
    }

    #[test]
    fn short_video_markers_only_match_whole_words() {
        assert_eq!(strip_noise("Song (Birthday Mix) [HD]"), "Song (Birthday Mix)");
        assert_eq!(strip_noise("Song (Nightdrive) [4K MV]"), "Song (Nightdrive)");
        assert_eq!(strip_noise("Song [Official Visualizer]"), "Song");
    }

    #[test]
    fn a_later_hyphen_in_a_track_name_does_not_replace_the_artist() {
        let (song, artist) = clean_terms("Ada — June - Live (Official Audio)", "channel");
        assert_eq!(artist, "Ada");
        assert_eq!(song, "June - Live");
    }

    #[test]
    fn a_suffix_without_an_artist_does_not_make_the_query_empty() {
        assert_eq!(clean_terms("Song [HD]", "VEVO"), ("Song".into(), "VEVO".into()));
        assert_eq!(clean_terms("Song", "AdaVeVo"), ("Song".into(), "Ada".into()));
        assert_eq!(clean_terms("Song", "Ada - Topic"), ("Song".into(), "Ada".into()));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Network check, run by hand: `cargo test live_lookup -- --ignored`.
    #[test]
    #[ignore]
    fn live_lookup_finds_a_well_known_song() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let q = TrackQuery {
            key: ("Bohemian Rhapsody".into(), "Queen".into()),
            album: "A Night at the Opera".into(),
            duration_ms: 354_000,
        };
        match lookup(&q) {
            Lookup::Found(lines) => assert!(lines.len() > 20, "got {} lines", lines.len()),
            _ => panic!("no lyrics found"),
        }
    }
}
