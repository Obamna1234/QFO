//! Log redaction tests (UniFetcher `ActivityLogFormatTest` pattern): a table
//! of tricky inputs and exactly what the scrubbed log shows for each.

use qfo_log::{Entry, ExportOptions, Log, ScrubContext};

fn ctx() -> ScrubContext {
    ScrubContext::new(
        &["/home/bob", "C:\\Users\\Bob", "/Users/bob"],
        &["bob", "José"],
    )
}

/// The scrubbed text of one free-text field, in a fresh log.
fn text(input: &str) -> String {
    let log = Log::new(ctx());
    log.record(Entry::info().text(input));
    log.view(0, false).lines.remove(0).text
}

fn text_with_names(input: &str) -> String {
    let log = Log::new(ctx());
    log.record(Entry::info().text(input));
    log.view(0, true).lines.remove(0).text
}

#[test]
fn free_text_table() {
    let cases: &[(&str, &str)] = &[
        // Links: user, password, port, path, query and fragment all go.
        (
            "GET https://bob:hunter2@example.com:8443/a/b?token=abc&x=1#frag failed",
            "GET <link> failed",
        ),
        ("see http://192.168.1.20:8080/admin", "see <link>"),
        (
            "open file:///home/bob/Music/a.mp3",
            "open file://<HOME>/Music/<file-1>.mp3",
        ),
        ("visit www.example.org/page?id=7.", "visit <link>"),
        ("ftp://user:pa55@ftp.host.net/x", "<link>"),
        ("mailto:bob@example.com", "<link>"),
        // E-mail addresses.
        ("mail bob.smith+music@example.co.uk now", "mail <email> now"),
        ("josé@exämple.de", "<email>"),
        // Secrets.
        ("password=hunter2 user=x", "password=<secret> user=x"),
        (
            "Cookie: sessionid=12345; token=abcd",
            "Cookie: <secret>; token=<secret>",
        ),
        (
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc",
            "Authorization: Bearer <secret>",
        ),
        ("api_key: 'sk-live-123'", "api_key: <secret>"),
        // Windows paths with user names, in every case.
        (
            "open C:\\Users\\Bob\\Music\\Mix\\a.mp3 failed",
            "open C:\\<HOME>\\Music\\<folder-1>\\<file-1>.mp3 failed",
        ),
        (
            "open C:\\USERS\\BOB\\Music\\a.mp3",
            "open C:\\<HOME>\\Music\\<file-1>.mp3",
        ),
        (
            "open c:/users/bob/music/a.mp3",
            "open c:/<HOME>/music/<file-1>.mp3",
        ),
        (
            "D:\\Users\\Alice\\Desktop\\x.flac",
            "D:\\<HOME>\\Desktop\\<file-1>.flac",
        ),
        (
            "C:\\Users\\Public\\Music\\x.mp3",
            "C:\\Users\\Public\\Music\\<file-1>.mp3",
        ),
        (
            "E:\\Music\\Albums\\x.mp3",
            "E:\\Music\\<folder-1>\\<file-1>.mp3",
        ),
        // Paths with spaces, inside quotes or not.
        (
            "cannot open \"C:\\Users\\Bob\\My Music\\Neon Harbour.mp3\": denied",
            "cannot open \"C:\\<HOME>\\<folder-1>\\<file-1>.mp3\": denied",
        ),
        (
            "cannot open 'C:\\Program Files\\QFO\\x y.dll'",
            "cannot open 'C:\\Program Files\\QFO\\<folder-1>'",
        ),
        (
            "cannot open C:\\Users\\Bob\\Road Trip\\Neon Harbour.mp3: access denied",
            "cannot open C:\\<HOME>\\<folder-1>\\<file-1>.mp3: access denied",
        ),
        (
            "(/Users/bob/Music/Mix Tape/b.m4a)",
            "(<HOME>/Music/<folder-1>/<file-1>.m4a)",
        ),
        // Verbatim and UNC paths.
        (
            "\\\\?\\C:\\Users\\Bob\\a.mp3",
            "\\\\?\\C:\\<HOME>\\<file-1>.mp3",
        ),
        (
            "\\\\?\\UNC\\nas\\music\\a.mp3",
            "\\\\?\\UNC\\<host>\\<share>\\<file-1>.mp3",
        ),
        (
            "from \\\\NAS-01\\Music\\Rock\\a.mp3",
            "from \\\\<host>\\<share>\\<folder-1>\\<file-1>.mp3",
        ),
        (
            "from //nas/music/a.mp3",
            "from //<host>/<share>/<file-1>.mp3",
        ),
        // macOS and Linux.
        (
            "/Users/bob/Library/Application Support/x",
            "<HOME>/Library/Application Support/<folder-1>",
        ),
        (
            "/Volumes/SANDISK/Music/a.mp3",
            "/Volumes/<device-1>/Music/<file-1>.mp3",
        ),
        (
            "/private/var/folders/xy/T/qfo/a.mp3",
            "/private/var/folders/<folder-1>/<folder-2>/qfo/<file-1>.mp3",
        ),
        ("/home/bob/Music/a.mp3", "<HOME>/Music/<file-1>.mp3"),
        ("/home/alice/x.ogg", "<HOME>/<file-1>.ogg"),
        (
            "/media/bob/SANDISK USB/a.mp3",
            "/media/<USER>/<device-1>/<file-1>.mp3",
        ),
        (
            "/run/media/bob/Backup/a.mp3",
            "/run/media/<USER>/<device-1>/<file-1>.mp3",
        ),
        ("/mnt/c/Users/Bob/a.mp3", "/mnt/c/<HOME>/<file-1>.mp3"),
        ("~/Music/a.mp3", "<HOME>/Music/<file-1>.mp3"),
        ("/root/x", "<HOME>/<folder-1>"),
        // Unicode user names.
        (
            "/home/José/Música/canción.mp3",
            "<HOME>/Música/<file-1>.mp3",
        ),
        (
            "C:\\Users\\Анна\\Музыка\\песня.mp3",
            "C:\\<HOME>\\<folder-1>\\<file-1>.mp3",
        ),
        ("user José is not allowed", "user <USER> is not allowed"),
        // The home folder twice, and the user name alone.
        (
            "copy /home/bob/a.mp3 to /home/bob/b.mp3",
            "copy <HOME>/<file-1>.mp3 to <HOME>/<file-2>.mp3",
        ),
        ("bob's files", "<USER>'s files"),
        // The same name twice gets the same number.
        (
            "/home/bob/a.mp3 and /home/bob/x/a.mp3",
            "<HOME>/<file-1>.mp3 and <HOME>/<folder-1>/<file-1>.mp3",
        ),
        // Phone paths.
        (
            "on qfo-phone:/0123456789abcdef0123456789abcdef/s10001/Music/Road Trip/a.mp3 now",
            "on <phone>/Music/<folder-1>/<file-1>.mp3 now",
        ),
        // Quoted file names.
        (
            "a temporary file 'Neon Harbour.mp3.qfo-part' is in the way",
            "a temporary file '<file-1>.qfo-part' is in the way",
        ),
        (
            "cannot open \"Slow Satellites.flac\"",
            "cannot open \"<file-1>.flac\"",
        ),
        (
            "choose 'File transfer' on the phone",
            "choose 'File transfer' on the phone",
        ),
        // Serials, hex, GUIDs, MACs, IP addresses.
        ("serial: R58M12ABCDE", "serial: <serial>"),
        ("device R58M12ABCDE gone", "device <serial> gone"),
        ("imei 356938035643809", "imei <serial>"),
        ("key 0123456789abcdef0123456789abcdef", "key <hex>"),
        ("vol {3F2504E0-4F89-11D3-9A0C-0305E82C3301}", "vol <guid>"),
        (
            "\\\\?\\Volume{3F2504E0-4F89-11D3-9A0C-0305E82C3301}\\",
            "\\\\?\\<folder-1>\\",
        ),
        (
            "mac 00:1A:2B:3C:4D:5E or 00-1a-2b-3c-4d-5e",
            "mac <mac> or <mac>",
        ),
        (
            "from 10.0.0.12 and 2001:db8::8a2e:370:7334",
            "from <ip> and <ip>",
        ),
        ("loopback ::1 or fe80::1%en0", "loopback <ip> or <ip>"),
        // Ordinary text is left alone.
        (
            "Connection timed out after 30 seconds",
            "Connection timed out after 30 seconds",
        ),
        (
            "at 14:02:11, 12 MB/s, 1/2 done, os error 32 (0x80070020)",
            "at 14:02:11, 12 MB/s, 1/2 done, os error 32 (0x80070020)",
        ),
        (
            "std::io::Error: kind NotFound",
            "std::io::Error: kind NotFound",
        ),
        (
            "No space left on device (os error 28)",
            "No space left on device (os error 28)",
        ),
    ];
    let mut bad = Vec::new();
    for (input, want) in cases {
        let got = text(input);
        if got != *want {
            bad.push(format!(
                "\n  input: {input:?}\n  want:  {want:?}\n  got:   {got:?}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.concat());
}

/// Free text QFO does not control (S0): a path runs to the end of its
/// clause, quoted names to their last quote, a word with a known extension
/// is a file name, and every other word that is not a common word or part
/// of a system message is hidden.
#[test]
fn uncontrolled_text_is_scrubbed_conservatively() {
    let cases: &[(&str, &str)] = &[
        // Unquoted paths with spaces in several folders (R1, P-M3).
        (
            "cannot open /home/bob/Music/Live At The Big Hall Deluxe/Song (Remix).flac (Permission denied (os error 13))",
            "cannot open <HOME>/Music/<folder-1>/<file-1>.flac (Permission denied (os error 13))",
        ),
        (
            "C:\\Users\\Bob\\Music\\Big Hall Deluxe\\Kanaryfilez: Access is denied. (os error 5)",
            "C:\\<HOME>\\Music\\<folder-1>\\<folder-2>: Access is denied. (os error 5)",
        ),
        // Quoted names with apostrophes inside (R2, P-M1).
        (
            "'Guns 'n' Roses - Paradise City.mp3' is larger than 4 GB",
            "'<file-1>.mp3' is larger than 4 GB",
        ),
        (
            "cannot open 'C:\\Music\\Rock 'n' Kanaryfilez.mp3' (denied)",
            "cannot open 'C:\\Music\\<file-1>.mp3' (denied)",
        ),
        // Bare names, with or without an extension (R3).
        (
            "Kanaryfilez (Remix).flac in Kanaryalbum Live At The Big Hall Deluxe",
            "<file-1>.flac in <text> At The <text>",
        ),
        ("Kanaryfilez in Kanaryalbum", "<text> in <text>"),
        // Tags and phone names that only ever appear in free text (P-L5).
        (
            "tag 'Kanarytagz' artist Kanarytagz unreadable",
            "tag '<text>' artist <text> unreadable",
        ),
        (
            "MTP device CANARYPHONE's Galaxy (CANARYDEV9X8Y7Z) not responding",
            "MTP device <text> (<serial>) not responding",
        ),
        // file: links and percent-encoded paths (P-L1).
        (
            "file:///home/bob/My Music/Big Hall/a b.mp3: gone",
            "file://<HOME>/<folder-1>/<folder-2>/<file-1>.mp3: gone",
        ),
        ("file://nas/share/x.mp3", "file://<host>/share/<file-1>.mp3"),
        (
            "%2Fhome%2Fbob%2FMusic%2FBig%20Hall%2Fa.mp3: not found",
            "<HOME>/Music/<folder-1>/<file-1>.mp3: not found",
        ),
        // Relative paths.
        ("Music/Kanaryalbum/x.mp3", "Music/<folder-1>/<file-1>.mp3"),
        // System messages stay readable.
        (
            "The process cannot access the file because it is being used by another process. (os error 32)",
            "The process cannot access the file because it is being used by another process. (os error 32)",
        ),
        (
            "called `Option::unwrap()` on a `None` value",
            "called `Option::unwrap()` on a `None` value",
        ),
        ("Input/output error (os error 5)", "Input/output error (os error 5)"),
        ("kind: NotFound, IsADirectory", "kind: NotFound, IsADirectory"),
    ];
    let mut bad = Vec::new();
    for (input, want) in cases {
        let got = text(input);
        if got != *want {
            bad.push(format!(
                "\n  input: {input:?}\n  want:  {want:?}\n  got:   {got:?}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.concat());
    // With full file names, file and folder names stay; tags and phone
    // names in free text are still hidden.
    assert_eq!(
        text_with_names("cannot open /home/bob/Big Hall/Song (Remix).flac (denied)"),
        "cannot open <HOME>/Big Hall/Song (Remix).flac (denied)"
    );
    assert_eq!(
        text_with_names("tag 'Kanarytagz' on CANARYPHONE's Galaxy"),
        "tag '<text>' on <text>"
    );
}

/// R4, P-L5: names are matched in one Unicode form, without invisible
/// characters, whatever form they come in.
#[test]
fn names_match_in_any_unicode_form() {
    let nfd = |s: &str| {
        s.replace('é', "e\u{301}")
            .replace('ë', "e\u{308}")
            .replace('Ñ', "N\u{303}")
            .replace('ú', "u\u{301}")
    };
    // José (a context user) in decomposed form, and with a zero-width
    // space inside.
    assert_eq!(
        text(&nfd("user José is not allowed")),
        "user <USER> is not allowed"
    );
    assert_eq!(
        text("user Jo\u{200b}sé is not allowed"),
        "user <USER> is not allowed"
    );
    assert_eq!(
        text("user ＪＯＳÉ is not allowed"),
        "user <USER> is not allowed"
    );
    // A home folder with a decomposed or zero-width user name, with full
    // file names on.
    let ctx = ScrubContext::new(&["/home/Zoë Ñandú"], &["zq7user"]);
    for input in [
        nfd("/home/Zoë Ñandú/Music/a.mp3"),
        "/home/Zo\u{200b}ë Ñandú/Music/a.mp3".to_string(),
        "/home/zq7\u{200b}user/Music/a.mp3".to_string(),
    ] {
        let log = Log::new(ctx.clone());
        log.record(Entry::info().text(input.clone()));
        log.record(Entry::info().file_path(input.clone()));
        for l in log.view(0, true).lines {
            assert_eq!(l.text, "<HOME>/Music/a.mp3", "{input:?}");
        }
    }
    // A typed name in one form is hidden in free text in the other.
    let log = Log::new(ctx);
    log.record(Entry::info().tag(nfd("Café Ñandú")));
    log.record(Entry::info().text("tag Café Ñandú unreadable"));
    assert_eq!(log.view(0, true).lines[1].text, "tag <tag-1> unreadable");
}

/// P-M2: only known extensions are shown after a placeholder; anything
/// else after a dot is part of the name.
#[test]
fn only_known_extensions_are_kept() {
    let log = Log::new(ScrubContext::new(&["/home/zq7user"], &["zq7user"]));
    log.record(Entry::info().folder_path("/home/zq7user/Music/St.Vincent/Masseduction"));
    log.record(
        Entry::error()
            .text("cannot open /home/zq7user/Music/St.Vincent: Permission denied (os error 13)"),
    );
    log.record(Entry::info().t("copied ").file("Notes for Dr.Sarah"));
    log.record(
        Entry::info()
            .t("copied ")
            .file_path("/home/zq7user/Music/Mixtape.zq7user"),
    );
    log.record(Entry::info().t("copied ").file("Ripped by JaneDoe.JaneDoe"));
    log.record(Entry::info().t("copied ").file("Neon Harbour.FLAC"));
    let got: Vec<String> = log
        .view(0, false)
        .lines
        .into_iter()
        .map(|l| l.text)
        .collect();
    assert_eq!(
        got,
        [
            "<HOME>/Music/<folder-1>/<folder-2>",
            "cannot open <HOME>/Music/<folder-1>: Permission denied (os error 13)",
            "copied <file-1>",
            "copied <HOME>/Music/<file-2>",
            "copied <file-3>",
            "copied <file-4>.FLAC",
        ]
    );
    let text = log.export(ExportOptions::default()).text;
    for secret in ["Vincent", "Sarah", "zq7user", "JaneDoe"] {
        assert!(!text.contains(secret), "{secret}");
    }
}

/// The junk-text list from the brief (Sevbify), in every kind of field.
#[test]
fn junk_text_list() {
    let rlo = "\u{202e}";
    let long = "x".repeat(600);
    let junk: Vec<String> = vec![
        String::new(),
        " ".into(),
        "🎵🔥".into(),
        "日本語の曲".into(),
        "<b>bold</b>".into(),
        "' OR 1=1 --".into(),
        "../../etc/passwd".into(),
        format!("evil{rlo}3pm.exe"),
        long.clone(),
        "%s%s%s".into(),
        "{}".into(),
        "null".into(),
    ];
    let cases: Vec<(&str, &str)> = vec![
        ("", ""),
        (" ", " "),
        ("🎵🔥", "🎵🔥"),
        ("日本語の曲", "<text>"),
        ("<b>bold</b>", "‹b›bold‹/b›"),
        ("' OR 1=1 --", "' OR 1=1 --"),
        ("../../etc/passwd", "../../<folder-1>/<folder-2>"),
        ("%s%s%s", "%s%s%s"),
        ("{}", "{}"),
        ("null", "null"),
    ];
    for (input, want) in &cases {
        assert_eq!(text(input), *want, "{input:?}");
    }
    // Invisible and reordering characters are dropped from free text.
    assert_eq!(text(&format!("evil{rlo}3pm.exe")), "<text>.exe");
    assert!(text(&long).len() <= 2100);

    // As file names, tags and device names they are all hidden, and the
    // log line stays one line.
    let log = Log::new(ctx());
    for j in &junk {
        log.record(
            Entry::warning()
                .t("x ")
                .file(j.clone())
                .t(" ")
                .tag(j.clone())
                .t(" ")
                .device(j.clone())
                .t(" ")
                .file_path(format!("/home/bob/{j}/{j}.mp3")),
        );
    }
    let e = log.export(ExportOptions::default());
    for line in e.text.lines().skip(4) {
        assert!(line.len() < 400, "{line}");
        assert!(line.contains("WARN"), "{line}");
    }
    assert!(!e.text.contains("bold"));
    assert!(!e.text.contains('\u{202e}'));
    assert!(!e.text.contains("日本語"));
}

#[test]
fn typed_fields_table() {
    let log = Log::new(ctx());
    log.record(
        Entry::info()
            .t("Drive connected: ")
            .device("SANDISK USB")
            .t(" (exFAT)"),
    );
    log.record(
        Entry::info()
            .t("Phone connected: ")
            .device("Bob's Galaxy S24")
            .t(" ")
            .serial("R58M12ABCDE"),
    );
    log.record(
        Entry::info()
            .t("Added 48 files from ")
            .folder_path("/media/bob/SANDISK USB/Music/Road Trip"),
    );
    log.record(
        Entry::warning()
            .code("QFO-W211")
            .t("No track number: ")
            .file_path("C:\\Users\\Bob\\Music\\Neon Harbour.mp3"),
    );
    log.record(
        Entry::info()
            .t("Sorted ")
            .tag("Neon Harbour")
            .t(" by ")
            .tag("The Paper Lanterns"),
    );
    log.record(Entry::info().t("Signed in as ").user("bobby"));
    log.record(
        Entry::info()
            .t("Copy to ")
            .folder("Road Trip")
            .t(" / ")
            .file("Neon Harbour.mp3"),
    );
    log.record(
        Entry::info()
            .t("Transfer started: 120 files to ")
            .folder_path("qfo-phone:/0123456789abcdef0123456789abcdef/s1/Music/Road Trip"),
    );
    // Free text that repeats names seen above is scrubbed too.
    log.record(Entry::error().text("copy of 'Road Trip' failed: SANDISK USB was removed (R58M12ABCDE); bobby; The Paper Lanterns"));

    let v = log.view(0, false);
    let got: Vec<&str> = v.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        got,
        [
            "Drive connected: <device-1> (exFAT)",
            "Phone connected: <device-2> <device-serial>",
            "Added 48 files from /media/<USER>/<device-1>/Music/<folder-1>",
            "No track number: C:\\<HOME>\\Music\\<file-1>.mp3",
            "Sorted <tag-1> by <tag-2>",
            "Signed in as <USER>",
            "Copy to <folder-1> / <file-1>.mp3",
            "Transfer started: 120 files to <phone>/Music/<folder-1>",
            "copy of '<folder-1>' failed: <device-1> was removed (<device-serial>); <USER>; <tag-2>",
        ]
    );
    assert_eq!(v.lines[3].code, Some("QFO-W211"));

    // With full file names: names stay, the rest is still hidden.
    let v = log.view(0, true);
    let got: Vec<&str> = v.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        got,
        [
            "Drive connected: <device-1> (exFAT)",
            "Phone connected: <device-2> <device-serial>",
            "Added 48 files from /media/<USER>/<device-1>/Music/Road Trip",
            "No track number: C:\\<HOME>\\Music\\Neon Harbour.mp3",
            "Sorted <tag-1> by <tag-2>",
            "Signed in as <USER>",
            "Copy to Road Trip / Neon Harbour.mp3",
            "Transfer started: 120 files to <phone>/Music/Road Trip",
            "copy of 'Road Trip' failed: <device-1> was removed (<device-serial>); <USER>; <tag-2>",
        ]
    );
}

#[test]
fn full_names_still_hide_users_serials_and_addresses() {
    let cases: &[(&str, &str)] = &[
        (
            "/home/bob/Music/Neon Harbour.mp3",
            "<HOME>/Music/Neon Harbour.mp3",
        ),
        ("D:\\Music\\bob\\x.mp3", "D:\\Music\\<USER>\\x.mp3"),
        ("D:\\Music\\R58M12ABCDE.mp3", "D:\\Music\\<serial>.mp3"),
        ("D:\\Music\\me@example.com.mp3", "D:\\Music\\<email>"),
        ("/home/bob/<script>.mp3", "<HOME>/‹script›.mp3"),
    ];
    for (input, want) in cases {
        assert_eq!(text_with_names(input), *want, "{input:?}");
    }
}

#[test]
fn hostile_entries_cannot_forge_lines() {
    let log = Log::new(ctx());
    let forged = "ok\n14:00:00 ERROR QFO-E104 forged line\r\n\u{1b}[2J\u{1b}[31mred\u{202e}\u{200b}<img src=x onerror=alert(1)>";
    log.record(
        Entry::warning()
            .t("Name: ")
            .text(forged)
            .t(" / ")
            .file("evil\n12:00:00 ERROR QFO-E101 x\u{202e}.mp3")
            .fix_text(forged),
    );
    log.record(Entry::info().t("next"));
    let e = log.export(ExportOptions::default());
    // Header (3 lines), blank, entry, its fix, next.
    let lines: Vec<&str> = e.text.lines().collect();
    assert_eq!(lines.len(), 7, "{}", e.text);
    assert!(
        lines[4].contains(" WARN  Name: ok\\n14:00:00 ERROR QFO-E104 "),
        "{}",
        lines[4]
    );
    assert!(lines[5].starts_with("               Fix: ok\\n"));
    assert!(lines[6].ends_with(" INFO  next"));
    for bad in ['\u{1b}', '\u{202e}', '\u{200b}', '\r', '<'] {
        assert!(!lines[4].contains(bad) || bad == '<', "{bad:?}");
    }
    assert!(!e.text.contains("<img"));
    assert!(lines[4].contains("‹"), "{}", lines[4]);
    assert!(!lines[4].contains("[2J"));
    // The file name is hidden whole.
    assert!(lines[4].ends_with(" / <file-1>.mp3"), "{}", lines[4]);
}

#[test]
fn context_from_the_environment_is_used() {
    // Whatever this machine's home folder is, it never shows.
    let ctx = ScrubContext::from_env();
    let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) else {
        return;
    };
    let home = home.to_string_lossy().into_owned();
    if home.len() < 2 {
        return;
    }
    let log = Log::new(ctx);
    let sep = if cfg!(windows) { "\\" } else { "/" };
    log.record(Entry::info().text(format!("open {home}{sep}Music{sep}a.mp3")));
    let t = log.view(0, false).lines.remove(0).text;
    // "<HOME>/Music/..." (a Windows drive letter stays: "C:\\<HOME>\\...").
    assert!(t.contains("<HOME>"), "{t}");
    assert!(t.ends_with(&format!("Music{sep}<file-1>.mp3")), "{t}");
    assert!(!t.contains(&home), "{t}");
}

/// Finding R7: other ways to write a home folder, drive-relative paths,
/// variables, removable drives named like `usb`, and this computer's name.
#[test]
fn more_home_folders_and_the_computer_name_are_hidden() {
    let cases: &[(&str, &str, &str)] = &[
        // (input, default, with names)
        (
            "~alice/Music/a.mp3 failed",
            "<HOME>/Music/<file-1>.mp3 failed",
            "<HOME>/Music/a.mp3 failed",
        ),
        ("see ~alice", "see <HOME>", "see <HOME>"),
        (
            "Users\\Leo\\Music\\a.mp3",
            "<HOME>\\Music\\<file-1>.mp3",
            "<HOME>\\Music\\a.mp3",
        ),
        (
            "..\\..\\Users\\Mia\\x.mp3",
            "..\\..\\<HOME>\\<file-1>.mp3",
            "..\\..\\<HOME>\\x.mp3",
        ),
        (
            "C:Users\\Kim\\Music\\a.mp3",
            "C:<HOME>\\Music\\<file-1>.mp3",
            "C:<HOME>\\Music\\a.mp3",
        ),
        (
            "$HOME/Music/a.mp3",
            "<HOME>/Music/<file-1>.mp3",
            "<HOME>/Music/a.mp3",
        ),
        (
            "${HOME}/Music/a.mp3",
            "<HOME>/Music/<file-1>.mp3",
            "<HOME>/Music/a.mp3",
        ),
        (
            "%USERPROFILE%\\Music\\a.mp3",
            "<HOME>\\Music\\<file-1>.mp3",
            "<HOME>\\Music\\a.mp3",
        ),
        (
            "%HOMEPATH%\\Music\\a.mp3",
            "<HOME>\\Music\\<file-1>.mp3",
            "<HOME>\\Music\\a.mp3",
        ),
        (
            "$XDG_DATA_HOME/x.json",
            "$XDG_DATA_HOME/<file-1>.json",
            "$XDG_DATA_HOME/x.json",
        ),
        (
            "/media/usb/Ein Buch.m4b",
            "/media/<device-1>/<file-1>.m4b",
            "/media/<device-1>/Ein Buch.m4b",
        ),
        (
            "/media/usb1/x/Ein Buch.m4b",
            "/media/<device-1>/<folder-1>/<file-1>.m4b",
            "/media/<device-1>/x/Ein Buch.m4b",
        ),
    ];
    for (input, plain, named) in cases {
        assert_eq!(text(input), *plain, "{input}");
        assert_eq!(text_with_names(input), *named, "{input}");
    }
    // The user names learnt there are hidden elsewhere too.
    let log = Log::new(ctx());
    log.record(Entry::info().text("~alice/a.mp3"));
    log.record(Entry::info().text("C:Users\\Kim\\a.mp3"));
    log.record(Entry::info().text("/media/usb/a.mp3"));
    log.record(Entry::info().file_path("/home/bob/Alice and Kim.mp3"));
    log.record(Entry::info().text("plug in a USB drive or card"));
    let lines = log.view(0, true).lines;
    assert_eq!(lines[3].text, "<HOME>/<USER> and <USER>.mp3");
    // "usb" was a drive, not a user name.
    assert_eq!(lines[4].text, "plug in a USB drive or card");

    // This computer's name, and its first part.
    let ctx = ScrubContext::new(&["/home/bob"], &["bob"]).with_hosts(&["Bobs-MacBook.local"]);
    let log = Log::new(ctx);
    log.record(Entry::info().file_path("/home/bob/Bobs-MacBook backup.mp3"));
    log.record(Entry::info().file_path("/home/bob/bobs-macbook.local.json"));
    let lines = log.view(0, true).lines;
    assert_eq!(lines[0].text, "<HOME>/<host> backup.mp3");
    assert_eq!(lines[1].text, "<HOME>/<host>.json");
}

/// Finding R8: a remembered name matches whichever apostrophe or quote
/// mark it is written with.
#[test]
fn remembered_names_match_any_apostrophe() {
    let log = Log::new(ctx());
    log.record(Entry::info().device("Bob's Galaxy S24"));
    log.record(Entry::info().file_path("/home/bob/Bob’s Galaxy S24 notes.mp3"));
    log.record(Entry::info().file_path("/home/bob/Bob`s Galaxy S24.mp3"));
    log.record(Entry::info().device("The “Big” Player"));
    log.record(Entry::info().file_path("/home/bob/the \"big\" player.mp3"));
    let lines = log.view(0, true).lines;
    assert_eq!(lines[0].text, "<device-1>");
    assert_eq!(lines[1].text, "<HOME>/<device-1> notes.mp3");
    assert_eq!(lines[2].text, "<HOME>/<device-1>.mp3");
    assert_eq!(lines[4].text, "<HOME>/<device-2>.mp3");
}

/// Finding R9: a file or folder named with one everyday word does not hide
/// that word in every message; other names are still hidden, as whole
/// words only.
#[test]
fn everyday_words_are_not_hidden_everywhere() {
    let log = Log::new(ctx());
    log.record(Entry::info().file_path("/home/bob/error.log"));
    log.record(Entry::info().folder_path("/home/bob/Backup"));
    log.record(Entry::info().file_path("/home/bob/Leonie.mp3"));
    log.record(Entry::info().text("an error in the backup of Leonie: copy error.log"));
    log.record(Entry::info().text("Leonie's and Leonies"));
    let lines = log.view(0, false).lines;
    assert_eq!(lines[0].text, "<HOME>/<file-1>.log");
    assert_eq!(lines[1].text, "<HOME>/<folder-1>");
    assert_eq!(
        lines[3].text,
        "an error in the backup of <file-2>: copy <file-1>.log"
    );
    assert_eq!(lines[4].text, "<file-2>'s and <text>");
}
