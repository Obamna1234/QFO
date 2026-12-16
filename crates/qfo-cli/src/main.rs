//! `qfo` command-line interface: the core's features, headless, for tests and
//! scripting. It never uses the network and never runs other programs.

use qfo_core::destfs::StdFs;
use qfo_core::events::{Event, EventSink, NullSink};
use qfo_core::journal::Journal;
use qfo_core::plan::{plan, OrderMethod, Plan, PlanOptions};
use qfo_core::queue::{NewTrack, Queue};
use qfo_core::scan::{scan, ScanOptions};
use qfo_core::sort::{SortBy, SortOptions};
use qfo_core::transfer::{ConflictPolicy, TransferControl, TransferEngine, TransferOptions};
use qfo_core::verify::verify_destination;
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

fn parse_args(raw: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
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
    Done(String, serde_json::Value),
    /// The command ran but found problems (exit code 1).
    Problems(String, serde_json::Value),
}

fn to_json<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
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
        report.issues.len()
    );
    for f in &report.files {
        text.push_str(&format!("  {}\n", f.path.display()));
    }
    for i in &report.issues {
        text.push_str(&format!("  ! {:?}: {}\n", i.kind, i.path.display()));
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
        .map(|(i, n)| format!("{:>5}. {n}\n", i + 1))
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
        p.dest_dir.display(),
        p.fs.name,
        p.fs.free_bytes
    );
    for f in &p.files {
        text.push_str(&format!("  {}\n", f.dest_name));
    }
    for i in &p.issues {
        text.push_str(&format!("  ! {:?} {}: {}\n", i.severity, i.code, i.message));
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
            eprintln!("{line}");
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
    let text = format!(
        "{} copied, {} skipped, {} earlier file(s) removed, {} bytes{}\n",
        report.copied,
        report.skipped,
        report.removed_earlier.len(),
        report.bytes_copied,
        if report.resumed_from > 0 {
            format!(" (resumed at file {})", report.resumed_from + 1)
        } else {
            String::new()
        }
    );
    Ok(Output::Done(text, to_json(&report)))
}

fn cmd_verify(a: &Args) -> Result<Output, Failure> {
    let dir = need(&a.journal_dir, "--journal-dir").map_err(Failure::Usage)?;
    let loaded = match &a.dest {
        Some(dest) => {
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
        text.push_str(&format!("  ! {p:?}\n"));
    }
    if report.ok() {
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

fn run(raw: &[String]) -> ExitCode {
    match raw.first().map(String::as_str) {
        None | Some("--help" | "-h" | "help") => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Some("--version" | "-V") => {
            println!("qfo {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let a = match parse_args(raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("qfo: {e}\n\n{}", usage());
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
            eprintln!("qfo: {e}\n\n{}", usage());
            ExitCode::from(2)
        }
        Err(Failure::Qfo(e)) => {
            if a.json {
                println!("{}", error_json(&e));
            } else {
                eprintln!("qfo: {}: {}\n  Fix: {}", e.code, e.message, e.fix);
            }
            ExitCode::from(1)
        }
        Err(Failure::Io(e)) => {
            eprintln!("qfo: {e}");
            ExitCode::from(1)
        }
    }
}

fn print_out(json: bool, text: &str, value: &serde_json::Value) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into())
        );
    } else {
        print!("{text}");
    }
}

fn main() -> ExitCode {
    // Arguments only select a subcommand and paths, never a security decision.
    // nosemgrep: rust.lang.security.args.args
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
    fn usage_names_the_program() {
        assert!(usage().starts_with("qfo "));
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
