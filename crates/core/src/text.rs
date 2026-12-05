//! Pure text rules from `reader.py`: `clean_text` (86-90) and `abbr_nick` (93-119).
//! These are deterministic, so they are unit-tested here (ADR-010).

use regex::Regex;
use std::sync::OnceLock;

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)https?://\S+").expect("url regex"))
}

fn emoji_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"[\x{10000}-\x{10FFFF}\x{2600}-\x{27BF}\x{2B00}-\x{2BFF}\x{2190}-\x{21FF}\x{FE00}-\x{FE0F}\x{200D}\x{20E3}\x{00A9}\x{00AE}\x{2122}]+",
        )
        .expect("emoji regex")
    })
}

fn ws_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("ws regex"))
}

fn non_digit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\D").expect("non-digit regex"))
}

fn english_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z]+").expect("english regex"))
}

fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// Strip URLs, drop emoji ranges, collapse whitespace and trim.
pub fn clean_text(text: &str, strip_emoji: bool) -> String {
    let mut s = url_re().replace_all(text, "").into_owned();
    if strip_emoji {
        s = emoji_re().replace_all(&s, "").into_owned();
    }
    ws_re().replace_all(&s, " ").trim().to_string()
}

/// Read-aloud nickname abbreviation (reader.py:93-119, user rules v2).
pub fn abbr_nick(nick: &str) -> String {
    let n = clean_text(nick, true);
    if n.is_empty() {
        return String::new();
    }
    // (1)(4): from the first CJK char, take two readable chars (CJK or ASCII alnum).
    if let Some(start) = n.char_indices().find(|(_, c)| is_cjk(*c)).map(|(i, _)| i) {
        let picked: String = n[start..]
            .chars()
            .filter(|c| is_cjk(*c) || c.is_ascii_alphanumeric())
            .take(2)
            .collect();
        if !picked.is_empty() {
            return picked;
        }
    }
    // (2): first 4 digits.
    let digits = non_digit_re().replace_all(&n, "").into_owned();
    if !digits.is_empty() {
        return digits.chars().take(4).collect();
    }
    // (3): first English word, up to 12 chars.
    if let Some(m) = english_re().find(&n) {
        let word: String = m.as_str().chars().take(12).collect();
        return word;
    }
    // (5): unreadable -> caller falls back to nick_fallback.
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_strips_url_emoji_and_collapses_space() {
        assert_eq!(clean_text("https://x.com/a  hi  there", true), "hi there");
        assert_eq!(clean_text("a😀b🎉c", true), "abc");
        assert_eq!(clean_text("  a\t\tb\n", true), "a b");
        assert_eq!(clean_text("a😀b", false), "a😀b");
        assert_eq!(clean_text("", true), "");
    }

    #[test]
    fn abbr_nick_matches_documented_rules() {
        // (1) pure Chinese -> first two CJK chars
        assert_eq!(abbr_nick("阿糖不甜"), "阿糖");
        // (2) numeric id -> first four digits
        assert_eq!(abbr_nick("9527123"), "9527");
        // (3) English -> first word (max 12)
        assert_eq!(abbr_nick("Tenzin Trinley"), "Tenzin");
        assert_eq!(abbr_nick("abcdefghijklmnop"), "abcdefghijkl");
        // (4) mixed -> from first CJK, take CJK/ASCII-alnum, max 2
        assert_eq!(abbr_nick("一2三"), "一2");
        assert_eq!(abbr_nick("魔渡v众生"), "魔渡");
        assert_eq!(abbr_nick("ᰔᩚƵHΛПG偉…"), "偉");
        // (5) pure symbols / emoji -> empty
        assert_eq!(abbr_nick("🎉🎉"), "");
        assert_eq!(abbr_nick("…—·"), "");
    }
}
