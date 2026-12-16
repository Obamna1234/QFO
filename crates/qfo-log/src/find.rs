//! Finding paths, quoted names and file names in free text.
//!
//! Free text is not under QFO's control, so these rules are conservative:
//! a path runs to the end of its clause (spaces and all), a quoted name
//! runs to the last closing quote before the clause ends, and a word with
//! a known audio, playlist or image extension is a file name. Hiding a
//! few words too many is acceptable; showing part of a name is not.

use crate::scrub::has_known_ext;
use crate::vocab;

pub(crate) const QUOTES: &[(char, char)] = &[
    ('"', '"'),
    ('\'', '\''),
    ('`', '`'),
    ('“', '”'),
    ('‘', '’'),
    ('„', '“'),
    ('‚', '‘'),
    ('«', '»'),
    ('»', '«'),
    ('‹', '›'),
    ('「', '」'),
    ('『', '』'),
];

pub(crate) fn closing_quote(c: char) -> Option<char> {
    QUOTES.iter().find(|(o, _)| *o == c).map(|&(_, cl)| cl)
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

/// Characters after which a path may start right away (`path=/x`, `(/x`).
const OPENERS: &str = "\"'`([{=:,;«“‘„‚「『";

/// Characters that end a path wherever they are (they cannot be in a
/// name on any system QFO supports, or mark up the text).
const HARD_STOPS: &str = "\"`|‹›<>*";

/// The longest quoted name and quoted path looked for (characters), so
/// text full of quotes takes linear time.
const MAX_QUOTED_NAME: usize = 256;
const MAX_QUOTED_PATH: usize = 1024;

/// Text as characters, with their byte offsets.
struct Chars<'a> {
    s: &'a str,
    cs: Vec<(usize, char)>,
}

impl<'a> Chars<'a> {
    fn new(s: &'a str) -> Self {
        Chars {
            s,
            cs: s.char_indices().collect(),
        }
    }
    fn n(&self) -> usize {
        self.cs.len()
    }
    fn ch(&self, i: usize) -> Option<char> {
        self.cs.get(i).map(|&(_, c)| c)
    }
    fn byte(&self, i: usize) -> usize {
        self.cs.get(i).map_or(self.s.len(), |&(b, _)| b)
    }
    fn slice(&self, a: usize, b: usize) -> &'a str {
        &self.s[self.byte(a)..self.byte(b)]
    }
    /// The end of the token at `i` (up to whitespace or a hard stop).
    fn token_end(&self, i: usize) -> usize {
        let mut j = i;
        while j < self.n() {
            let c = self.ch(j).unwrap_or(' ');
            if c.is_whitespace() || HARD_STOPS.contains(c) {
                break;
            }
            j += 1;
        }
        j
    }
    /// Whether `i` ends a clause: `: `, `; `, `, ` (or at the end).
    fn clause_end(&self, i: usize) -> bool {
        matches!(self.ch(i), Some(':' | ';' | ','))
            && self.ch(i + 1).is_none_or(char::is_whitespace)
    }
}

/// Whether the token `t` (with separators) is ordinary text such as
/// `MB/s`, `1/2` or `input/output`, not a relative path.
fn plain_slashes(t: &str) -> bool {
    if t.contains("://") {
        return true;
    }
    t.split(is_sep).all(|p| {
        let p = p.trim_matches(|c: char| !c.is_alphanumeric());
        !p.is_empty() && !has_known_ext(p) && vocab::all_known(p)
    })
}

/// Whether a variable (`$HOME`, `${HOME}`, `%USERPROFILE%`) starts at `i`
/// and is followed by a separator; returns the index after the variable.
fn variable_at(t: &Chars<'_>, i: usize) -> Option<usize> {
    let name = |from: usize| {
        let mut j = from;
        while t
            .ch(j)
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            j += 1;
        }
        j
    };
    let first_ok = |j: usize| t.ch(j).is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let end = match t.ch(i)? {
        '$' if t.ch(i + 1) == Some('{') && first_ok(i + 2) => {
            let j = name(i + 2);
            (t.ch(j) == Some('}')).then_some(j + 1)?
        }
        '$' if first_ok(i + 1) => name(i + 1),
        '%' if first_ok(i + 1) => {
            let j = name(i + 1);
            (t.ch(j) == Some('%')).then_some(j + 1)?
        }
        _ => return None,
    };
    t.ch(end).is_some_and(is_sep).then_some(end)
}

/// Whether a path starts at character `i`.
fn starts_at(t: &Chars<'_>, i: usize) -> bool {
    let Some(c) = t.ch(i) else {
        return false;
    };
    let prev = if i == 0 { None } else { t.ch(i - 1) };
    let soft = prev.is_none_or(|p| !(p.is_alphanumeric() || "_-.$%~".contains(p)));
    let hard = prev.is_none_or(|p| p.is_whitespace() || OPENERS.contains(p));
    let next = t.ch(i + 1);
    // C:\ and C:/, and C:Folder\x (relative to the drive's current folder).
    if c.is_ascii_alphabetic() && next == Some(':') && soft {
        match t.ch(i + 2) {
            Some(d) if is_sep(d) => return true,
            Some(d) if d.is_alphanumeric() => {
                let end = t.token_end(i + 2);
                return t.slice(i + 2, end).contains(is_sep);
            }
            _ => {}
        }
    }
    // \\server\share, \\?\C:\
    if c == '\\' && next == Some('\\') {
        return soft && t.ch(i + 2).is_some_and(|c| !c.is_whitespace());
    }
    if c == '/' {
        return hard && next.is_some_and(|d| !d.is_whitespace());
    }
    // \Users\x (from the root of the current drive)
    if c == '\\' {
        return hard && next.is_some_and(|d| d.is_alphanumeric() || d == '.');
    }
    // ~/x, ~\x, ~alice/x, ~alice
    if c == '~' && soft {
        match next {
            Some(d) if is_sep(d) => return true,
            Some(d) if d.is_alphabetic() => {
                let mut j = i + 1;
                while t
                    .ch(j)
                    .is_some_and(|c| c.is_alphanumeric() || "._-".contains(c))
                {
                    j += 1;
                }
                return t
                    .ch(j)
                    .is_none_or(|c| is_sep(c) || c.is_whitespace() || ",;:)'\"".contains(c));
            }
            None => return false,
            _ => return false,
        }
    }
    if (c == '$' || c == '%') && soft {
        return variable_at(t, i).is_some();
    }
    if c == 'q' && soft && t.s[t.byte(i)..].starts_with("qfo-phone:/") {
        return true;
    }
    relative_at(t, i)
}

/// Whether a relative path starts at `i`: `Music/Album/x.mp3`,
/// `..\..\Users\x`, `./x`.
fn relative_at(t: &Chars<'_>, i: usize) -> bool {
    let Some(c) = t.ch(i) else {
        return false;
    };
    let prev = if i == 0 { None } else { t.ch(i - 1) };
    let hard = prev.is_none_or(|p| p.is_whitespace() || OPENERS.contains(p));
    if (c.is_alphanumeric() || c == '.' || c == '_') && hard {
        let end = t.token_end(i);
        let tok = t.slice(i, end);
        if tok.contains(is_sep) && !plain_slashes(tok) {
            return true;
        }
    }
    false
}

/// For a group `(` at `k` inside a path: whether it is part of a name
/// (`Song (Remix).flac`, `Program Files (x86)\x`) rather than text after
/// the path (`/x/y (os error 2)`).
fn group_continues(t: &Chars<'_>, k: usize) -> bool {
    let mut depth = 0;
    let mut m = k;
    while m < t.n() {
        match t.ch(m) {
            Some('(') => depth += 1,
            Some(')') => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        m += 1;
    }
    if m >= t.n() {
        return false;
    }
    match t.ch(m + 1) {
        Some(c) if c == '.' || c == '-' || is_sep(c) || c.is_alphanumeric() => {
            // "(Remix).flac" or "(x86)\": unless it ends the clause ("(x).").
            !(c == '.' && t.ch(m + 2).is_none_or(char::is_whitespace))
        }
        Some(' ') => {
            let end = t.token_end(m + 2);
            let w = t.slice(m + 2, end);
            w.contains(is_sep) || has_known_ext(w)
        }
        _ => false,
    }
}

/// Where a quoted span that starts at `i` ends (the index of its closing
/// quote): the last closing quote before the clause ends, preferring one
/// after a known file extension.
fn quoted_end(t: &Chars<'_>, i: usize, close: char, max: usize) -> Option<usize> {
    let mut last = None;
    let mut with_ext = None;
    let mut k = i;
    while k < t.n() && k - i <= max {
        let c = t.ch(k).unwrap_or(' ');
        if c == close && k > i && t.ch(k + 1).is_none_or(|d| !d.is_alphanumeric()) {
            last = Some(k);
            // An extension ends in a letter or digit, at most 8 characters
            // after the dot.
            let ext_end = k > 0 && t.ch(k - 1).is_some_and(char::is_alphanumeric);
            if ext_end && has_known_ext(t.slice(i.max(k.saturating_sub(12)), k)) {
                with_ext = Some(k);
            }
        }
        if last.is_some() && (t.clause_end(k) || c == '\n') {
            break;
        }
        k += 1;
    }
    with_ext.or(last)
}

/// Where a path that starts at `i` ends.
fn path_end(t: &Chars<'_>, i: usize) -> usize {
    let n = t.n();
    let quote = (i > 0)
        .then(|| t.ch(i - 1))
        .flatten()
        .filter(|_| i < 2 || t.ch(i - 2).is_none_or(|p| !p.is_alphanumeric()))
        .and_then(closing_quote);
    if let Some(q) = quote {
        if let Some(j) = quoted_end(t, i, q, MAX_QUOTED_PATH) {
            return j;
        }
    }
    let mut j = i;
    while j < n {
        let c = t.ch(j).unwrap_or(' ');
        if HARD_STOPS.contains(c) || t.clause_end(j) {
            break;
        }
        if c.is_whitespace() {
            match t.ch(j + 1) {
                None => break,
                Some(w) if w.is_whitespace() => break,
                Some('(') => {
                    if group_continues(t, j + 1) {
                        j += 1;
                        continue;
                    }
                    break;
                }
                _ => {}
            }
            // Another path (not a word with a slash inside this one).
            if starts_at(t, j + 1) && !relative_at(t, j + 1) {
                break;
            }
        }
        j += 1;
    }
    // "x.mp3 now": the name ends at its extension.
    let last_sep = (i..j).rev().find(|&k| t.ch(k).is_some_and(is_sep));
    let mut w = last_sep.map_or(i, |k| k + 1);
    while w < j {
        let e = (w..j)
            .find(|&k| t.ch(k).is_some_and(char::is_whitespace))
            .unwrap_or(j);
        if e < j && has_known_ext(t.slice(w, e)) {
            j = e;
            break;
        }
        w = e + 1;
    }
    // Trailing punctuation is not part of the path.
    while j > i {
        let c = t.ch(j - 1).unwrap_or(' ');
        let opened = |o: char| (i..j).any(|k| t.ch(k) == Some(o));
        let strip = matches!(c, '.' | ',' | ':' | ';' | '!' | '?' | '\'' | '’')
            || (c == ')' && !opened('('))
            || (c == ']' && !opened('['))
            || (c == '}' && !opened('{'))
            || c.is_whitespace();
        if !strip {
            break;
        }
        j -= 1;
    }
    j
}

/// Decodes `%20`-style escapes in every word that has them, so an encoded
/// path (`%2Fhome%2Fbob`) is found like any other. A word whose escapes do
/// not decode to text is left as it is.
pub(crate) fn percent_decode(s: &str) -> std::borrow::Cow<'_, str> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let escaped = |w: &[u8], i: usize| {
        w[i] == b'%' && i + 2 < w.len() && hex(w[i + 1]).is_some() && hex(w[i + 2]).is_some()
    };
    let has = |w: &str| {
        let b = w.as_bytes();
        (0..b.len().saturating_sub(2)).any(|i| escaped(b, i))
    };
    if !has(s) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for (i, w) in s.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if !has(w) {
            out.push_str(w);
            continue;
        }
        let b = w.as_bytes();
        let mut bytes = Vec::with_capacity(b.len());
        let mut k = 0;
        while k < b.len() {
            if k + 2 < b.len() && escaped(b, k) {
                bytes.push(hex(b[k + 1]).unwrap_or(0) * 16 + hex(b[k + 2]).unwrap_or(0));
                k += 3;
            } else {
                bytes.push(b[k]);
                k += 1;
            }
        }
        match String::from_utf8(bytes) {
            Ok(d) => out.push_str(&d),
            Err(_) => out.push_str(w),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Byte ranges of the paths in `s`.
pub(crate) fn find_paths(s: &str) -> Vec<(usize, usize)> {
    let t = Chars::new(s);
    let mut found = Vec::new();
    let mut i = 0;
    while i < t.n() {
        if !starts_at(&t, i) {
            i += 1;
            continue;
        }
        let j = path_end(&t, i);
        if j > i + 1 || (j == i + 1 && !t.ch(i).is_some_and(is_sep)) {
            found.push((t.byte(i), t.byte(j)));
        }
        i = j.max(i + 1);
    }
    found
}

/// `file:` links: byte ranges of the `file://host` prefix and of the path
/// after it. The path runs to the end of its clause, like other paths.
pub(crate) fn find_file_urls(s: &str) -> Vec<((usize, usize), (usize, usize))> {
    let t = Chars::new(s);
    let lower = s.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut i = 0;
    while i < t.n() {
        let b = t.byte(i);
        let soft = i == 0 || t.ch(i - 1).is_some_and(|p| !p.is_alphanumeric());
        if !(soft && lower[b..].starts_with("file:")) {
            i += 1;
            continue;
        }
        let mut k = i + 5;
        if t.ch(k) == Some('/') && t.ch(k + 1) == Some('/') {
            k += 2;
            // The host, up to the path's first separator.
            while t.ch(k).is_some_and(|c| !is_sep(c) && !c.is_whitespace()) {
                k += 1;
            }
        }
        let path_start = k;
        let mut j = path_end(&t, path_start);
        if j <= path_start {
            j = t.token_end(path_start);
        }
        found.push((
            (t.byte(i), t.byte(path_start)),
            (t.byte(path_start), t.byte(j)),
        ));
        i = j.max(i + 1);
    }
    found
}

/// Byte ranges of quoted file names (the text between the quotes).
pub(crate) fn find_quoted_names(s: &str) -> Vec<(usize, usize)> {
    let t = Chars::new(s);
    let mut found = Vec::new();
    let mut i = 0;
    while i < t.n() {
        let c = t.ch(i).unwrap_or(' ');
        let opens = closing_quote(c).is_some()
            && (i == 0 || !t.ch(i - 1).is_some_and(char::is_alphanumeric))
            && i + 1 < t.n();
        if !opens {
            i += 1;
            continue;
        }
        let close = closing_quote(c).unwrap_or(c);
        match quoted_end(&t, i + 1, close, MAX_QUOTED_NAME) {
            Some(j) if j > i + 1 => {
                let inner = t.slice(i + 1, j);
                if !inner.contains(is_sep) && has_known_ext(inner) {
                    found.push((t.byte(i + 1), t.byte(j)));
                    i = j + 1;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    found
}

/// Byte ranges of bare file names: a word ending in a known extension
/// (`Neon Harbour.mp3`), with the unknown words before it when `absorb`.
pub(crate) fn find_ext_names(s: &str, absorb: bool) -> Vec<(usize, usize)> {
    // Whitespace-separated tokens.
    let mut toks: Vec<(usize, usize)> = Vec::new();
    let mut start = None;
    for (b, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match (start, c.is_whitespace()) {
            (None, false) => start = Some(b),
            (Some(a), true) => {
                toks.push((a, b));
                start = None;
            }
            _ => {}
        }
    }
    let lead = |t: &str| {
        t.len()
            - t.trim_start_matches(['(', '[', '{', '"', '\'', '«', '“', '‘'])
                .len()
    };
    let trail = |t: &str| {
        t.len()
            - t.trim_end_matches([
                '.', ',', ':', ';', '!', '?', ')', ']', '}', '"', '\'', '»', '”', '’',
            ])
            .len()
    };
    let mut found: Vec<(usize, usize)> = Vec::new();
    for (k, &(a, b)) in toks.iter().enumerate() {
        let tok = &s[a..b];
        if tok.contains(is_sep) {
            continue;
        }
        let mut a2 = a + lead(tok);
        let mut b2 = b - trail(tok);
        if a2 >= b2 {
            continue;
        }
        // "(Remix).flac": the closing bracket is part of the name.
        let core = &s[a2..b];
        if core.contains(").") || core.contains("].") {
            b2 = b - trail(&s[a..b]).min(b - a2);
            if s[a..a2].ends_with('(') || s[a..a2].ends_with('[') {
                a2 -= 1;
            }
        }
        if !has_known_ext(&s[a2..b2]) {
            continue;
        }
        let mut from = a2;
        if absorb && a2 == a {
            let mut p = k;
            while p > 0 {
                let (pa, pb) = toks[p - 1];
                let prev = &s[pa..pb];
                let ends_clause = prev.ends_with([':', ';', ',']);
                let in_found = found.last().is_some_and(|&(_, fb)| fb > pa);
                if ends_clause
                    || in_found
                    || prev.contains(is_sep)
                    || !prev.chars().any(char::is_alphanumeric)
                    || vocab::all_known(prev)
                {
                    break;
                }
                from = pa + lead(prev);
                if lead(prev) > 0 {
                    break;
                }
                p -= 1;
            }
        }
        found.push((from, b2));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(s: &str) -> Vec<&str> {
        find_paths(s).into_iter().map(|(a, b)| &s[a..b]).collect()
    }

    #[test]
    fn finds_paths_in_text() {
        assert_eq!(paths("open /home/bob/a.mp3 now"), ["/home/bob/a.mp3"]);
        assert_eq!(
            paths("open C:\\Users\\Bob\\My Song.mp3: denied"),
            ["C:\\Users\\Bob\\My Song.mp3"]
        );
        assert_eq!(
            paths("in \"C:\\Program Files\\x y\\z\" ok"),
            ["C:\\Program Files\\x y\\z"]
        );
        assert_eq!(
            paths("C:\\Program Files (x86)\\QFO\\qfo.exe"),
            ["C:\\Program Files (x86)\\QFO\\qfo.exe"]
        );
        assert_eq!(paths("speed 12 MB/s and 1/2"), Vec::<&str>::new());
        assert_eq!(paths("Input/output error"), Vec::<&str>::new());
        assert_eq!(paths("copy /a/b.mp3 /c/d."), ["/a/b.mp3", "/c/d"]);
        assert_eq!(
            paths("share \\\\server\\music\\x"),
            ["\\\\server\\music\\x"]
        );
        assert_eq!(paths("(/Users/bob/Music)"), ["/Users/bob/Music"]);
        assert_eq!(paths("a / b"), Vec::<&str>::new());
        assert_eq!(
            paths("at qfo-phone:/0123/s1/Music/x.mp3"),
            ["qfo-phone:/0123/s1/Music/x.mp3"]
        );
    }

    #[test]
    fn paths_run_to_the_end_of_the_clause() {
        assert_eq!(
            paths("cannot open /home/x/Big Hall Deluxe/Song (Remix).flac (os error 2)"),
            ["/home/x/Big Hall Deluxe/Song (Remix).flac"]
        );
        assert_eq!(
            paths("/Users/Bob Smith/Music/Live At The Hall/x: Access is denied."),
            ["/Users/Bob Smith/Music/Live At The Hall/x"]
        );
        assert_eq!(
            paths("cannot open 'C:\\Music\\Rock 'n' Roll.mp3' (denied)"),
            ["C:\\Music\\Rock 'n' Roll.mp3"]
        );
        assert_eq!(
            paths("Music/Kanaryalbum/x is gone"),
            ["Music/Kanaryalbum/x is gone"]
        );
        assert_eq!(paths("~alice/x and ~/y"), ["~alice/x and", "~/y"]);
        assert_eq!(
            paths("$HOME/Music, %USERPROFILE%\\x"),
            ["$HOME/Music", "%USERPROFILE%\\x"]
        );
        assert_eq!(paths("at C:Users\\Kim\\a.mp3"), ["C:Users\\Kim\\a.mp3"]);
        assert_eq!(paths("at ..\\..\\Users\\Mia"), ["..\\..\\Users\\Mia"]);
        assert_eq!(paths("path=/a b/c.mp3;"), ["/a b/c.mp3"]);
    }

    #[test]
    fn finds_file_links() {
        let s = "open file:///home/bob/My Music/a.mp3: gone";
        let f = find_file_urls(s);
        assert_eq!(f.len(), 1);
        assert_eq!(&s[f[0].0 .0..f[0].0 .1], "file://");
        assert_eq!(&s[f[0].1 .0..f[0].1 .1], "/home/bob/My Music/a.mp3");
    }

    #[test]
    fn finds_quoted_names() {
        let s = "can't open 'Don't Stop.mp3' or \"a.flac\" or 'File transfer'";
        let got: Vec<&str> = find_quoted_names(s)
            .into_iter()
            .map(|(a, b)| &s[a..b])
            .collect();
        assert_eq!(got, ["Don't Stop.mp3", "a.flac"]);
        let s = "'Guns 'n' Roses - Paradise City.mp3' is larger";
        let got: Vec<&str> = find_quoted_names(s)
            .into_iter()
            .map(|(a, b)| &s[a..b])
            .collect();
        assert_eq!(got, ["Guns 'n' Roses - Paradise City.mp3"]);
    }

    #[test]
    fn finds_bare_file_names() {
        let s = "Kanaryfilez (Remix).flac in Kanaryalbum: cannot open Neon Harbour.mp3, ok";
        let got: Vec<&str> = find_ext_names(s, true)
            .into_iter()
            .map(|(a, b)| &s[a..b])
            .collect();
        assert_eq!(got, ["Kanaryfilez (Remix).flac", "Neon Harbour.mp3"]);
        let got: Vec<&str> = find_ext_names(s, false)
            .into_iter()
            .map(|(a, b)| &s[a..b])
            .collect();
        assert_eq!(got, ["(Remix).flac", "Harbour.mp3"]);
    }
}
