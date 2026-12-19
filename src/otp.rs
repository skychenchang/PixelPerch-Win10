//! One-time codes in notifications and clipboard text: found and copied
//! locally, masked on screen, never logged.

/// Words that mark a nearby number as a one-time code.
const KEYWORDS: [&str; 14] = [
    "验证码", "校验码", "动态码", "确认码", "安全码", "登录码", "短信码", "verification code", "verify code", "security code", "one-time", "otp", "passcode", "code",
];

/// How close a number must be to such a word (in characters).
const NEAR: usize = 40;

fn lower_chars(s: &str) -> Vec<char> {
    s.chars().flat_map(|c| c.to_lowercase()).collect()
}

fn keyword_spans(chars: &[char]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    for kw in KEYWORDS {
        let k: Vec<char> = kw.chars().collect();
        if k.is_empty() || k.len() > chars.len() {
            continue;
        }
        for i in 0..=chars.len() - k.len() {
            if chars[i..i + k.len()] == k[..] {
                spans.push((i, i + k.len()));
            }
        }
    }
    spans
}

/// The one-time code in `text`, if there is one: 4 to 8 digits near a word
/// like "code" or "验证码".
pub fn detect(text: &str) -> Option<String> {
    let chars = lower_chars(text);
    let spans = keyword_spans(&chars);
    if spans.is_empty() {
        return None;
    }
    let mut best: Option<(usize, String)> = None;
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        let len = i - start;
        if !(4..=8).contains(&len) {
            continue;
        }
        let before = start.checked_sub(1).map(|p| chars[p]);
        let after = chars.get(i).copied();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '.') || after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '.') {
            continue;
        }
        // Amounts, dates and percentages are not codes.
        if after.is_some_and(|c| matches!(c, '年' | '月' | '日' | '%' | '元' | '块' | '万' | '亿')) {
            continue;
        }
        // Closest keyword: before the number is better than after it.
        let mut score: Option<usize> = None;
        for &(s, e) in &spans {
            let cost = if e <= start {
                start - e
            } else if s >= i {
                NEAR + (s - i) / 2
            } else {
                0
            };
            if cost <= NEAR {
                score = Some(score.map_or(cost, |b: usize| b.min(cost)));
            }
        }
        let Some(score) = score else { continue };
        let code: String = chars[start..i].iter().collect();
        if best.as_ref().is_none_or(|(b, _)| score < *b) {
            best = Some((score, code));
        }
    }
    best.map(|(_, code)| code)
}

/// `text` with its one-time code hidden behind dots, for drawing on screen.
pub fn mask(text: &str) -> String {
    match detect(text) {
        Some(code) => {
            let dots = "\u{2022}".repeat(code.len());
            text.replace(&code, &dots)
        }
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_codes_in_chinese_and_english_messages() {
        assert_eq!(detect("【银行】您的验证码为123456，5分钟内有效。"), Some("123456".into()));
        assert_eq!(detect("验证码: 4821"), Some("4821".into()));
        assert_eq!(detect("Your verification code is 908172"), Some("908172".into()));
        assert_eq!(detect("OTP 1234-5678").as_deref(), Some("1234"), "first standalone run near the word");
        assert_eq!(detect("Use code 87654321 to sign in"), Some("87654321".into()));
    }

    #[test]
    fn ignores_numbers_that_are_not_codes() {
        assert_eq!(detect("Your order 123456 has shipped"), None, "no keyword");
        assert_eq!(detect("Total 123456789 points"), None, "too long");
        assert_eq!(detect("Price 1234.56"), None, "a decimal");
        assert_eq!(detect("2026年1234月"), None);
        assert_eq!(detect("call 13800138000 for code"), None, "phone number");
        assert_eq!(detect(""), None);
    }

    #[test]
    fn masking_hides_only_the_code() {
        assert_eq!(mask("您的验证码为123456，5分钟内有效"), "您的验证码为••••••，5分钟内有效");
        assert_eq!(mask("no code here"), "no code here");
        assert_eq!(mask("code 4821 please"), "code •••• please");
    }
}
