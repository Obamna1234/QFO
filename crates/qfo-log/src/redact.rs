//! Neutralising hostile text, and hiding links, addresses, secrets and
//! serial-like tokens in free text. Paths and known names are handled in
//! `scrub`, which keeps the numbering of placeholders.

use regex::{Captures, Regex};
use std::sync::LazyLock;

/// The most combining marks kept on one character (so "zalgo" text cannot
/// spill over neighbouring lines in the view).
const MAX_MARKS: usize = 2;

/// Text split into pieces. Protected pieces are output already scrubbed
/// (placeholders, and what is kept around them): later steps leave them
/// alone, so a placeholder is never scrubbed twice.
#[derive(Debug, Default)]
pub(crate) struct Segs {
    pub v: Vec<(String, bool)>,
}

impl Segs {
    pub fn new(s: String) -> Self {
        Segs {
            v: vec![(s, false)],
        }
    }

    /// Runs `f` on every unprotected piece; `Some(pieces)` replaces it.
    pub fn replace(&mut self, mut f: impl FnMut(&str) -> Option<Vec<(String, bool)>>) {
        let old = std::mem::take(&mut self.v);
        for (s, protected) in old {
            if protected || s.is_empty() {
                self.v.push((s, protected));
                continue;
            }
            match f(&s) {
                Some(parts) => self
                    .v
                    .extend(parts.into_iter().filter(|(t, _)| !t.is_empty())),
                None => self.v.push((s, false)),
            }
        }
    }

    /// Replaces each match of `re` for which `f` gives pieces.
    pub fn regex(&mut self, re: &Regex, f: impl Fn(&Captures) -> Option<Vec<(String, bool)>>) {
        self.replace(|s| {
            let mut out = Vec::new();
            let mut last = 0;
            for c in re.captures_iter(s) {
                let m = c.get(0).expect("group 0");
                if let Some(parts) = f(&c) {
                    out.push((s[last..m.start()].to_string(), false));
                    out.extend(parts);
                    last = m.end();
                }
            }
            if last == 0 && out.is_empty() {
                return None;
            }
            out.push((s[last..].to_string(), false));
            Some(out)
        })
    }

    /// Replaces each whole match of `re` with `placeholder`.
    pub fn hide(&mut self, re: &Regex, placeholder: &str) {
        self.regex(re, |_| Some(vec![(placeholder.to_string(), true)]));
    }

    /// The text, and how many placeholders it holds.
    pub fn finish(self) -> (String, usize) {
        let mut hidden = 0;
        let mut out = String::new();
        for (s, protected) in self.v {
            if protected {
                hidden += s.matches('<').count();
            }
            out.push_str(&s);
        }
        (out, hidden)
    }
}

/// Characters that are invisible or reorder text: bidirectional controls,
/// zero-width characters, line and paragraph separators, byte order marks,
/// tag characters and the like.
pub fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
        | '\u{fff0}'..='\u{fffb}'
        | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e007f}')
}

fn is_combining(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036f}'
        | '\u{0483}'..='\u{0489}'
        | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}'
        | '\u{20d0}'..='\u{20ff}'
        | '\u{fe20}'..='\u{fe2f}')
}

/// The form every value is matched in (finding R4): invisible and
/// reordering characters removed (a zero-width space inside a user name
/// must not hide it from the scrubber), then Unicode compatibility
/// normalisation (NFKC: "e" plus a combining accent is "é", a full-width
/// "Ｂｏｂ" is "Bob").
pub fn normalize(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.chars().filter(|&c| !is_invisible(c)).nfkc().collect()
}

/// Makes text safe to show on one line of the log: ANSI escape sequences
/// are removed; newlines, tabs and other control characters, and invisible
/// or reordering characters, become visible escapes (`\n`, `\u{202e}`);
/// `<` and `>` become `‹` and `›`, so text can never look like one of the
/// scrubber's placeholders or like markup; long runs of combining marks
/// are cut; and the text is cut to `max_chars` characters.
pub fn neutralize(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars * 4));
    let mut chars = s.chars().peekable();
    let mut n = 0;
    let mut marks = 0;
    while let Some(c) = chars.next() {
        if n >= max_chars {
            out.push('…');
            break;
        }
        // ANSI: ESC [ ... final, ESC ] ... BEL/ST, ESC x, and the C1 CSI.
        if c == '\u{1b}' || c == '\u{9b}' {
            let csi = if c == '\u{9b}' {
                true
            } else {
                match chars.peek() {
                    Some('[') => {
                        chars.next();
                        true
                    }
                    Some(']') => {
                        chars.next();
                        while let Some(d) = chars.next() {
                            if d == '\u{7}' {
                                break;
                            }
                            if d == '\u{1b}' {
                                if chars.peek() == Some(&'\\') {
                                    chars.next();
                                }
                                break;
                            }
                        }
                        continue;
                    }
                    Some(d) if ('@'..='_').contains(d) => {
                        chars.next();
                        continue;
                    }
                    _ => false,
                }
            };
            if csi {
                while let Some(&d) = chars.peek() {
                    chars.next();
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                    if !(' '..='?').contains(&d) {
                        break;
                    }
                }
                continue;
            }
        }
        if is_combining(c) {
            marks += 1;
            if marks > MAX_MARKS {
                continue;
            }
        } else {
            marks = 0;
        }
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push('‹'),
            '>' => out.push('›'),
            c if c.is_control() || is_invisible(c) => {
                out.push_str(&format!("\\u{{{:x}}}", c as u32));
            }
            c => out.push(c),
        }
        n += 1;
    }
    out
}

fn re(s: &str) -> Regex {
    Regex::new(s).expect("valid pattern")
}

static URL: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)\b(?:[a-z][a-z0-9+.\-]{1,15}://|www\.|mailto:)[^\s"'`‹›<>]+"#));
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| re(r"[\p{L}\p{N}._%+\-]+@[\p{L}\p{N}\-]+(?:\.[\p{L}\p{N}\-]+)+"));
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(bearer|basic|token)(\s+)[A-Za-z0-9._~+/=\-]{6,}"));
static SECRET_KV: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"(?i)\b(password|passwd|pwd|passphrase|pass|token|access_token|refresh_token|id_token|secret|client_secret|api[_-]?key|apikey|access[_-]?key|private[_-]?key|auth|authorization|cookie|set-cookie|sessionid|session_id|session|sid|sig|signature)(\s*[:=]\s*)("[^"]*"|'[^']*'|[^\s,;&]+)"#,
    )
});
static GUID: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\{?\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b\}?")
});
static MAC: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:(?:[0-9a-f]{2}:){5}[0-9a-f]{2}|(?:[0-9a-f]{2}-){5}[0-9a-f]{2}|[0-9a-f]{4}\.[0-9a-f]{4}\.[0-9a-f]{4})\b",
    )
});
static IPV6_CANDIDATE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)[0-9a-f]{0,4}(?::[0-9a-f]{0,4}){2,7}(?:%[0-9a-z]+)?"));
static IPV4: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b(?::\d{1,5})?",
    )
});
static SERIAL_KEY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(serial(?:\s*number)?|serial_number|s/n|sn|iserial|imei|meid|udid|device\s*id|device_id|hwid)(\s*[:=#]\s*|\s+)([\p{L}\p{N}][\p{L}\p{N}\-]{3,})",
    )
});
static HEX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:0x)?[0-9a-f]{16,}\b"));
static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"\b[\p{L}\p{N}]{8,}\b"));

/// Hides links (with any user name, password, port, path or query),
/// e-mail addresses, bearer tokens and `password=...`-style secrets.
pub(crate) fn links(segs: &mut Segs) {
    segs.hide(&URL, "<link>");
    segs.hide(&EMAIL, "<email>");
    segs.regex(&BEARER, |c| {
        Some(vec![
            (format!("{}{}", &c[1], &c[2]), false),
            ("<secret>".into(), true),
        ])
    });
    segs.regex(&SECRET_KV, |c| {
        Some(vec![
            (format!("{}{}", &c[1], &c[2]), false),
            ("<secret>".into(), true),
        ])
    });
}

/// Whether `s` is an IPv6 address (with "::" shortening, an optional IPv4
/// tail is not accepted here; the IPv4 rule hides that part).
fn is_ipv6(s: &str) -> bool {
    let s = s.split('%').next().unwrap_or("");
    if !s.bytes().any(|b| b.is_ascii_digit()) {
        return false;
    }
    let double = s.matches("::").count();
    if double > 1 || s.contains(":::") {
        return false;
    }
    let groups: Vec<&str> = if double == 1 {
        s.split("::")
            .flat_map(|h| h.split(':'))
            .filter(|g| !g.is_empty())
            .collect()
    } else {
        s.split(':').collect()
    };
    let ok = groups
        .iter()
        .all(|g| (1..=4).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_hexdigit()));
    ok && if double == 1 {
        !groups.is_empty() && groups.len() <= 7
    } else {
        groups.len() == 8
    }
}

/// Whether a run of 8+ letters and digits looks like a serial number.
fn looks_like_serial(t: &str) -> bool {
    let digits = t.chars().filter(char::is_ascii_digit).count();
    let letters = t.chars().count() - digits;
    let upper = t.chars().any(char::is_uppercase);
    if t.len() <= 10 && (t.starts_with("0x") || t.starts_with("0X")) {
        return false; // an error code such as 0x80070005
    }
    if letters == 0 {
        return digits >= 10;
    }
    (upper && digits >= 2) || (digits >= 4 && letters >= 2)
}

/// Hides GUIDs, MAC and IP addresses, serial numbers and long hex strings.
pub(crate) fn tokens(segs: &mut Segs) {
    segs.hide(&GUID, "<guid>");
    segs.hide(&MAC, "<mac>");
    segs.replace(|s| {
        let mut out = Vec::new();
        let mut last = 0;
        for m in IPV6_CANDIDATE.find_iter(s) {
            let before = s[..m.start()].chars().next_back();
            let after = s[m.end()..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == ':'));
            if edge(before) && edge(after) && is_ipv6(m.as_str()) {
                out.push((s[last..m.start()].to_string(), false));
                out.push(("<ip>".to_string(), true));
                last = m.end();
            }
        }
        if out.is_empty() {
            return None;
        }
        out.push((s[last..].to_string(), false));
        Some(out)
    });
    segs.hide(&IPV4, "<ip>");
    segs.regex(&SERIAL_KEY, |c| {
        Some(vec![
            (format!("{}{}", &c[1], &c[2]), false),
            ("<serial>".into(), true),
        ])
    });
    segs.hide(&HEX, "<hex>");
    segs.regex(&TOKEN, |c| {
        looks_like_serial(&c[0]).then(|| vec![("<serial>".to_string(), true)])
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &str) -> String {
        let mut segs = Segs::new(neutralize(s, 10_000));
        links(&mut segs);
        tokens(&mut segs);
        segs.finish().0
    }

    #[test]
    fn neutralize_escapes_controls_and_markup() {
        assert_eq!(neutralize("a\nb\rc\td", 100), "a\\nb\\rc\\td");
        assert_eq!(
            neutralize("x\u{202e}y\u{200b}z", 100),
            "x\\u{202e}y\\u{200b}z"
        );
        assert_eq!(neutralize("<b>bold</b>", 100), "‹b›bold‹/b›");
        assert_eq!(neutralize("\u{1b}[31mred\u{1b}[0m", 100), "red");
        assert_eq!(neutralize("\u{1b}]0;title\u{7}after", 100), "after");
        assert_eq!(neutralize("\u{0}\u{7f}\u{85}", 100), "\\u{0}\\u{7f}\\u{85}");
        assert_eq!(neutralize("abcdef", 3), "abc…");
        let zalgo = format!("e{}", "\u{301}".repeat(50));
        assert_eq!(neutralize(&zalgo, 100).chars().count(), 3);
        assert_eq!(neutralize("日本語 🎵 é", 100), "日本語 🎵 é");
    }

    #[test]
    fn normalize_composes_and_drops_invisibles() {
        assert_eq!(normalize("Zoe\u{308} N\u{303}andu\u{301}"), "Zoë Ñandú");
        assert_eq!(normalize("zq7\u{200b}user\u{202e}"), "zq7user");
        assert_eq!(normalize("Ｂｏｂ"), "Bob");
    }

    #[test]
    fn ipv6_rules() {
        for ok in [
            "fe80::1",
            "2001:db8::8a2e:370:7334",
            "::1",
            "2001:0db8:0000:0000:0000:ff00:0042:8329",
        ] {
            assert!(is_ipv6(ok), "{ok}");
        }
        for bad in ["14:02:11", "a::b", "1:::2", "1::2::3", "12:34"] {
            assert!(!is_ipv6(bad), "{bad}");
        }
    }

    #[test]
    fn serial_rules() {
        assert!(looks_like_serial("R58M12ABCDE"));
        assert!(looks_like_serial("123456789012"));
        assert!(looks_like_serial("a1b2c3d4"));
        assert!(!looks_like_serial("0x80070005"));
        assert!(!looks_like_serial("windows11"));
        assert!(!looks_like_serial("Transfer"));
        assert!(!looks_like_serial("20261215"));
    }

    #[test]
    fn free_text_tokens() {
        assert_eq!(
            run("see https://bob:pw@host:8443/a?b=c#d now"),
            "see <link> now"
        );
        assert_eq!(run("mail bob.smith+x@example.co.uk."), "mail <email>.");
        assert_eq!(
            run("password=hunter2; token: abc"),
            "password=<secret>; token: <secret>"
        );
        assert_eq!(
            run("Authorization: Bearer abcdef123456"),
            "Authorization: Bearer <secret>"
        );
        assert_eq!(
            run("at 192.168.1.20:8080 or fe80::1%eth0"),
            "at <ip> or <ip>"
        );
        assert_eq!(run("mac 00:1A:2b:3C:4d:5E"), "mac <mac>");
        assert_eq!(run("{3F2504E0-4F89-11D3-9A0C-0305E82C3301}"), "<guid>");
        assert_eq!(run("id 0123456789abcdef0123"), "id <hex>");
        assert_eq!(run("serial: R58M12ABCDE"), "serial: <serial>");
        assert_eq!(
            run("at 14:02:11 os error 2 (0x80070005)"),
            "at 14:02:11 os error 2 (0x80070005)"
        );
    }
}
