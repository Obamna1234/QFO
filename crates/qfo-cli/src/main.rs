//! `qfo` command-line interface: the core's features, headless, for tests and
//! scripting. It never uses the network and never runs other programs.

use qfo_core::destfs::StdFs;
use qfo_core::events::{Event, EventSink, NullSink, ScanIssueKind};
use qfo_core::journal::Journal;
use qfo_core::plan::{plan, OrderMethod, Plan, PlanOptions};
use qfo_core::queue::{NewTrack, Queue};
use qfo_core::scan::{scan, ScanOptions};
use qfo_core::sort::{SortBy, SortOptions};
use qfo_core::transfer::{ConflictPolicy, TransferControl, TransferEngine, TransferOptions};
use qfo_core::verify::{verify_destination, VerifyProblem};
use qfo_core::QfoError;
use serde::Serialize;
use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> String {
    format!(
        "qfo {} - Quick File Organiser

Usage:
  qfo scan <file-or-folder>... [--out <queue.json>] [--no-tags] [--json]
  qfo sort <queue.json> [--by auto|title|artist|filename] [--ignore-the] [--out <file>] [--json]
  qfo plan <queue.json> --dest <folder> [--method both|numbered-prefix|timestamps]
           [--playlist <name>] [--journal-dir <folder>] [--json]
  qfo transfer <queue.json> --dest <folder> --journal-dir <folder>
           [--method both|numbered-prefix|timestamps] [--conflict keep-both|skip|replace]
           [--replace-earlier] [--playlist <name>] [--no-verify] [--events] [--json]
  qfo verify --journal-dir <folder> [--dest <folder>] [--json]
  qfo --help | --version

The queue file lists tracks in order. 'scan' writes it, 'sort' reorders it,
'plan' checks a destination, 'transfer' copies (and resumes), 'verify' reads
the destination back.",
        env!("CARGO_PKG_VERSION")
    )
}

/// Parsed command-line options.
#[derive(Debug, Default, PartialEq)]
struct Args {
    command: String,
    positional: Vec<String>,
    out: Option<PathBuf>,
    dest: Option<PathBuf>,
    journal_dir: Option<PathBuf>,
    method: Option<OrderMethod>,
    conflict: Option<ConflictPolicy>,
    by: Option<SortBy>,
    playlist: Option<String>,
    ignore_the: bool,
    no_tags: bool,
    no_verify: bool,
    replace_earlier: bool,
    events: bool,
    json: bool,
}

/// The usage lines of one command, for its usage errors (the whole text
/// buried the line that mattered).
fn command_usage(command: &str) -> Option<String> {
    let text = usage();
    let start = text.find(&format!("  qfo {command} "))?;
    let rest = &text[start..];
    let end = rest[1..]
        .find("\n  qfo ")
        .map(|i| i + 1)
        .unwrap_or_else(|| rest.find("\n\n").unwrap_or(rest.len()));
    Some(rest[..end].trim_end().to_string())
}

/// A usage error: the problem, the command's own usage, and where to find
/// the rest.
fn usage_error(command: &str, problem: &str) -> String {
    match command_usage(command) {
        Some(u) => format!(
            "qfo: {}

Usage:
{u}

See 'qfo --help'.
",
            shown(problem)
        ),
        None => format!(
            "qfo: {}

{}
",
            shown(problem),
            usage()
        ),
    }
}

fn parse_args(raw: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    // "--dest=folder" is the same as "--dest folder".
    let raw: Vec<String> = raw
        .iter()
        .flat_map(|r| match r.split_once('=') {
            Some((k, v)) if k.starts_with("--") && !k.contains(char::is_whitespace) => {
                vec![k.to_string(), v.to_string()]
            }
            _ => vec![r.clone()],
        })
        .collect();
    let mut it = raw.iter();
    a.command = it.next().cloned().ok_or("no command given")?;
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "--out" => a.out = Some(PathBuf::from(value("--out")?)),
            "--dest" => a.dest = Some(PathBuf::from(value("--dest")?)),
            "--journal-dir" => a.journal_dir = Some(PathBuf::from(value("--journal-dir")?)),
            "--method" => {
                let v = value("--method")?;
                a.method = Some(OrderMethod::parse(&v).ok_or(format!("unknown method '{v}'"))?);
            }
            "--conflict" => {
                let v = value("--conflict")?;
                a.conflict = Some(
                    ConflictPolicy::parse(&v).ok_or(format!("unknown conflict policy '{v}'"))?,
                );
            }
            "--by" => {
                let v = value("--by")?;
                a.by = Some(match v.as_str() {
                    "auto" => SortBy::Auto,
                    "title" => SortBy::Title,
                    "artist" => SortBy::Artist,
                    "filename" | "file-name" => SortBy::FileName,
                    _ => return Err(format!("unknown sort key '{v}'")),
                });
            }
            "--playlist" => a.playlist = Some(value("--playlist")?),
            "--ignore-the" => a.ignore_the = true,
            "--no-tags" => a.no_tags = true,
            "--no-verify" => a.no_verify = true,
            "--replace-earlier" => a.replace_earlier = true,
            "--events" => a.events = true,
            "--json" => a.json = true,
            "--" => a.positional.extend(it.by_ref().cloned()),
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            _ => a.positional.push(arg.clone()),
        }
    }
    Ok(a)
}

/// What a command produced: printed as JSON or as text.
enum Output {
    Done(String, String),
    /// The command ran but found problems (exit code 1).
    Problems(String, String),
}

/// JSON text for `v`, serialised directly (building a `serde_json::Value`
/// tree first used ~5 KB per scanned file: 505 MB for 100,000; finding L4).
fn to_json<T: Serialize>(v: &T) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".into())
}

fn error_json(e: &QfoError) -> serde_json::Value {
    serde_json::json!({ "error": e })
}

fn need<T: Clone>(v: &Option<T>, name: &str) -> Result<T, String> {
    v.clone().ok_or_else(|| format!("{name} is required"))
}

fn one_queue(a: &Args) -> Result<PathBuf, String> {
    match a.positional.as_slice() {
        [q] => Ok(PathBuf::from(q)),
        _ => Err("give exactly one queue file".into()),
    }
}

fn cmd_scan(a: &Args) -> Result<Output, Failure> {
    if a.positional.is_empty() {
        return Err(Failure::Usage("give at least one file or folder".into()));
    }
    let roots: Vec<PathBuf> = a.positional.iter().map(PathBuf::from).collect();
    let opts = ScanOptions {
        read_tags: !a.no_tags,
        ..ScanOptions::default()
    };
    let report = scan(&roots, &opts, &NullSink);
    let mut q = Queue::new();
    q.push(report.files.iter().cloned().map(NewTrack::from).collect());
    if let Some(out) = &a.out {
        q.save(out)
            .map_err(|e| Failure::Io(format!("cannot save the queue: {e}")))?;
    }
    let mut text = format!(
        "{} audio file(s) found, {} issue(s)\n",
        report.files.len(),
        report.issue_count()
    );
    for f in &report.files {
        text.push_str(&format!("  {}\n", shown_path(&f.path)));
    }
    for i in &report.issues {
        text.push_str(&format!("  ! {:?}: {}\n", i.kind, shown_path(&i.path)));
    }
    if report.more_issues > 0 {
        text.push_str(&format!("  ! ...and {} more\n", report.more_issues));
    }
    // A file or folder that was asked for and is not there (or is a network
    // path) is a failure, not a quiet empty result (finding C1 note).
    let unusable = report
        .issues
        .iter()
        .filter(|i| matches!(i.kind, ScanIssueKind::Missing | ScanIssueKind::NotLocal))
        .count();
    if unusable > 0 {
        text.push_str(&format!(
            "{unusable} of the given files or folders cannot be used (not found, or not on this computer)\n"
        ));
        return Ok(Output::Problems(text, to_json(&report)));
    }
    Ok(Output::Done(text, to_json(&report)))
}

fn cmd_sort(a: &Args) -> Result<Output, Failure> {
    let path = one_queue(a).map_err(Failure::Usage)?;
    let mut q = Queue::load(&path).map_err(Failure::Qfo)?;
    q.sort(SortOptions {
        by: a.by.unwrap_or_default(),
        ignore_the: a.ignore_the,
    });
    let out = a.out.clone().unwrap_or(path);
    q.save(&out)
        .map_err(|e| Failure::Io(format!("cannot save the queue: {e}")))?;
    let names: Vec<String> = q.tracks().iter().map(|t| t.file_name()).collect();
    let text = names
        .iter()
        .enumerate()
        .map(|(i, n)| format!("{:>5}. {}\n", i + 1, shown(n)))
        .collect();
    Ok(Output::Done(text, to_json(&q.tracks())))
}

fn make_plan(a: &Args) -> Result<Plan, Failure> {
    let path = one_queue(a).map_err(Failure::Usage)?;
    let dest = need(&a.dest, "--dest").map_err(Failure::Usage)?;
    let q = Queue::load(&path).map_err(Failure::Qfo)?;
    let mut po = PlanOptions::new(a.method.unwrap_or(OrderMethod::Both));
    po.playlist = a.playlist.clone();
    po.journal_dir = a.journal_dir.clone();
    plan(q.tracks(), &dest, &po, &StdFs).map_err(Failure::Qfo)
}

fn plan_text(p: &Plan) -> String {
    let mut text = format!(
        "{} file(s), {} bytes to {} ({}, {:?} free)\n",
        p.files.len(),
        p.total_bytes,
        shown_path(&p.dest_dir),
        shown(&p.fs.name),
        p.fs.free_bytes
    );
    for f in &p.files {
        text.push_str(&format!("  {}\n", shown(&f.dest_name)));
    }
    for i in &p.issues {
        text.push_str(&format!(
            "  ! {:?} {}: {}\n",
            i.severity,
            i.code,
            shown(&i.message.to_string())
        ));
    }
    text
}

fn cmd_plan(a: &Args) -> Result<Output, Failure> {
    let p = make_plan(a)?;
    let text = plan_text(&p);
    if p.is_blocked() {
        Ok(Output::Problems(text, to_json(&p)))
    } else {
        Ok(Output::Done(text, to_json(&p)))
    }
}

/// Prints each event as one JSON line on stderr.
struct StderrEvents;

impl EventSink for StderrEvents {
    fn emit(&self, event: Event) {
        if let Ok(line) = serde_json::to_string(&event) {
            err(&format!("{}\n", json_shown(&line)));
        }
    }
}

fn cmd_transfer(a: &Args) -> Result<Output, Failure> {
    let journal_dir = need(&a.journal_dir, "--journal-dir").map_err(Failure::Usage)?;
    let p = make_plan(a)?;
    let mut o = TransferOptions::new(journal_dir);
    o.conflict = a.conflict.unwrap_or_default();
    o.verify = !a.no_verify;
    o.replace_earlier = a.replace_earlier;
    let sink: &dyn EventSink = if a.events { &StderrEvents } else { &NullSink };
    let report = TransferEngine::new()
        .run(&p, &StdFs, &o, &TransferControl::default(), sink)
        .map_err(Failure::Qfo)?;
    // Each file counted once (C2-L4).
    let c = report.counts;
    let mut text = format!(
        "{} copied now, {} already there, {} copied before the resume, {} skipped, \
         {} earlier file(s) removed, {} bytes{}\n",
        c.copied_now,
        c.already_there,
        c.done_before,
        c.skipped,
        report.removed_earlier.len(),
        report.bytes_copied,
        if report.resumed_from > 0 {
            format!(" (resumed at file {})", report.resumed_from + 1)
        } else {
            String::new()
        }
    );
    if let Some(problem) = &report.journal_problem {
        text.push_str(&format!("  ! {}\n", shown(&problem.to_string())));
    }
    Ok(Output::Done(text, to_json(&report)))
}

fn cmd_verify(a: &Args) -> Result<Output, Failure> {
    let dir = need(&a.journal_dir, "--journal-dir").map_err(Failure::Usage)?;
    let loaded = match &a.dest {
        Some(dest) => {
            if qfo_core::fsinfo::Places::read().is_network(dest) {
                return Err(Failure::Io(
                    "the destination is on a network drive or share, or is a device path; QFO only works with drives on this computer"
                        .into(),
                ));
            }
            let dest = std::fs::canonicalize(dest)
                .map_err(|e| Failure::Io(format!("cannot open the destination: {e}")))?;
            Journal::load_for(&dir, &dest)
        }
        None => Journal::load(&dir),
    };
    let journal = loaded
        .map_err(Failure::Qfo)?
        .ok_or_else(|| Failure::Io("no transfer journal in that folder".into()))?;
    let report = verify_destination(&journal, &StdFs);
    let mut text = format!(
        "{} file(s) checked, {} hash(es) matched\n",
        report.checked, report.hashes_matched
    );
    for p in &report.problems {
        let line = match p {
            VerifyProblem::Unfinished { pending } => format!(
                "the transfer has not finished: {pending} file(s) not copied yet \
                 (resume the transfer, then verify again)"
            ),
            other => format!("{other:?}"),
        };
        text.push_str(&format!("  ! {}\n", shown(&line)));
    }
    if report.ok() && report.other_audio > 0 {
        text.push_str(&format!(
            "OK: contents and order of the transferred files match, but {} other audio file(s) in this folder are mixed in\n",
            report.other_audio
        ));
        Ok(Output::Done(text, to_json(&report)))
    } else if report.ok() {
        text.push_str("OK: contents and order match\n");
        Ok(Output::Done(text, to_json(&report)))
    } else {
        Ok(Output::Problems(text, to_json(&report)))
    }
}

enum Failure {
    Usage(String),
    Qfo(QfoError),
    Io(String),
}

/// The command whose own help is asked for: `qfo <command> --help` (or
/// `-h`, before a `--`) and `qfo help <command>`. `None` if none is.
fn help_for(raw: &[String]) -> Option<&str> {
    let (first, rest) = raw.split_first()?;
    if first == "help" {
        return rest.first().map(String::as_str);
    }
    rest.iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--help" || a == "-h")
        .then_some(first.as_str())
}

/// `qfo <command> --help`: that command's usage (finding C2 nit: it used
/// to answer "unknown option '--help'").
fn command_help(command: &str) -> Option<String> {
    Some(format!(
        "Usage:\n{}\n\nSee 'qfo --help' for every command.\n",
        command_usage(command)?
    ))
}

fn run(raw: &[String]) -> ExitCode {
    if let Some(command) = help_for(raw) {
        return match command_help(command) {
            Some(text) => {
                out(&text);
                ExitCode::SUCCESS
            }
            None => {
                err(&usage_error(
                    command,
                    &format!("unknown command '{command}'"),
                ));
                ExitCode::from(2)
            }
        };
    }
    match raw.first().map(String::as_str) {
        None | Some("--help" | "-h" | "help") => {
            out(&format!("{}\n", usage()));
            return ExitCode::SUCCESS;
        }
        Some("--version" | "-V") => {
            out(&format!("qfo {}\n", env!("CARGO_PKG_VERSION")));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let a = match parse_args(raw) {
        Ok(a) => a,
        Err(e) => {
            err(&usage_error(
                raw.first().map(String::as_str).unwrap_or(""),
                &e,
            ));
            return ExitCode::from(2);
        }
    };
    let result = match a.command.as_str() {
        "scan" => cmd_scan(&a),
        "sort" => cmd_sort(&a),
        "plan" => cmd_plan(&a),
        "transfer" => cmd_transfer(&a),
        "verify" => cmd_verify(&a),
        other => Err(Failure::Usage(format!("unknown command '{other}'"))),
    };
    match result {
        Ok(Output::Done(text, json)) => {
            print_out(a.json, &text, &json);
            ExitCode::SUCCESS
        }
        Ok(Output::Problems(text, json)) => {
            print_out(a.json, &text, &json);
            ExitCode::from(1)
        }
        Err(Failure::Usage(e)) => {
            err(&usage_error(&a.command, &e));
            ExitCode::from(2)
        }
        Err(Failure::Qfo(e)) => {
            if a.json {
                out(&format!("{}\n", json_shown(&error_json(&e).to_string())));
            } else {
                err(&format!(
                    "qfo: {}: {}\n  Fix: {}\n",
                    e.code,
                    shown(&e.message.to_string()),
                    e.fix
                ));
            }
            ExitCode::from(1)
        }
        Err(Failure::Io(e)) => {
            err(&format!("qfo: {}\n", shown(&e)));
            ExitCode::from(1)
        }
    }
}

fn print_out(json: bool, text: &str, value: &str) {
    if json {
        out(&format!("{}\n", json_shown(value)));
    } else {
        out(text);
    }
}

/// Text from files (names, tags, paths, messages that quote them) made safe
/// for a terminal (finding L1): control characters (ESC, OSC/CSI starters,
/// line breaks that could forge output lines, NUL, DEL, C1) and characters
/// that reorder or hide text (bidi overrides, zero-width) are shown as
/// `\u{..}` escapes instead of being sent to the terminal.
fn shown(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() || qfo_core::naming::is_deceptive_char(c) {
            o.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            o.push(c);
        }
    }
    o
}

/// JSON text with the same characters escaped as `\uXXXX` (serde_json
/// leaves DEL, C1 controls such as the 8-bit CSI U+009B, and bidi
/// characters raw). They can only occur inside strings, so the result is
/// equivalent JSON.
fn json_shown(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        // Raw line breaks are only ever serde_json's own layout.
        if c != '\n' && (c.is_control() || qfo_core::naming::is_deceptive_char(c)) {
            let mut units = [0u16; 2];
            for u in c.encode_utf16(&mut units) {
                o.push_str(&format!("\\u{:04x}", u));
            }
        } else {
            o.push(c);
        }
    }
    o
}

fn shown_path(p: &std::path::Path) -> String {
    shown(&p.to_string_lossy())
}

/// Writes to standard output. A closed pipe (`qfo scan | head`) ends the
/// output quietly instead of panicking like `print!` (finding L5).
fn out(text: &str) {
    use std::io::Write;
    let mut so = std::io::stdout().lock();
    if let Err(e) = so.write_all(text.as_bytes()).and_then(|_| so.flush()) {
        if e.kind() != std::io::ErrorKind::BrokenPipe {
            err(&format!("qfo: cannot write the output: {e}\n"));
        }
    }
}

/// Writes to standard error, ignoring failures (nowhere left to report).
fn err(text: &str) {
    use std::io::Write;
    let _ = std::io::stderr().lock().write_all(text.as_bytes());
}

fn main() -> ExitCode {
    // Arguments only select a subcommand and paths, never a security decision.
    // nosemgrep: rust.lang.security.args-os.args-os
    let raw: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    run(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Result<Args, String> {
        parse_args(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn terminal_output_is_cleaned() {
        let evil = "a\u{1b}]0;pwned\u{7}\nFAKE LINE\u{9b}2J\u{202e}gpj.mp3";
        let s = shown(evil);
        assert!(!s.chars().any(|c| c.is_control()), "{s}");
        assert!(!s.contains('\u{202e}'));
        assert!(s.contains("\\u{1b}") && s.contains("\\u{a}"));
        let v = serde_json::json!({ "name": evil, "list": [1, 2] });
        let j = json_shown(&serde_json::to_string_pretty(&v).unwrap());
        assert!(!j.chars().any(|c| c.is_control() && c != '\n'), "{j}");
        assert!(!j.contains('\u{202e}'));
        let back: serde_json::Value = serde_json::from_str(&j).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn usage_names_the_program() {
        assert!(usage().starts_with("qfo "));
    }

    /// `qfo transfer --help` shows the command's usage instead of
    /// "unknown option" (cycle 2 nit).
    #[test]
    fn every_command_has_its_own_help() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for c in ["scan", "sort", "plan", "transfer", "verify"] {
            assert_eq!(help_for(&args(&[c, "--help"])), Some(c));
            assert_eq!(help_for(&args(&[c, "x.json", "-h"])), Some(c));
            assert_eq!(help_for(&args(&["help", c])), Some(c));
            let h = command_help(c).unwrap();
            assert!(h.contains(&format!("qfo {c} ")), "{h}");
        }
        assert!(command_help("transfer").unwrap().contains("--journal-dir"));
        // After "--" it is a file name.
        assert_eq!(help_for(&args(&["scan", "--", "--help"])), None);
        assert_eq!(help_for(&args(&["help"])), None);
        assert!(command_help("nope").is_none());
    }

    #[test]
    fn parses_transfer() {
        let a = args(&[
            "transfer",
            "q.json",
            "--dest",
            "/d",
            "--journal-dir",
            "/j",
            "--method",
            "numbered-prefix",
            "--conflict",
            "replace",
            "--no-verify",
            "--json",
        ])
        .unwrap();
        assert_eq!(a.command, "transfer");
        assert_eq!(a.positional, vec!["q.json"]);
        assert_eq!(a.method, Some(OrderMethod::NumberedPrefix));
        assert_eq!(a.conflict, Some(ConflictPolicy::Replace));
        assert!(a.no_verify && a.json);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(args(&[]).is_err());
        assert!(args(&["plan", "--dest"]).is_err());
        assert!(args(&["plan", "--method", "fast"]).is_err());
        assert!(args(&["plan", "--exec", "x"]).is_err());
        assert!(args(&["sort", "--by", "mood"]).is_err());
        // Anything after "--" is a path, even if it looks like an option.
        let a = args(&["scan", "--", "--json"]).unwrap();
        assert_eq!(a.positional, vec!["--json"]);
        assert!(!a.json);
    }
}
