//! Runs the `qfo` binary end to end: scan -> sort -> plan -> transfer -> verify.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const WAV: &[u8] = include_bytes!("../../qfo-core/tests/fixtures/tiny.wav");

fn qfo(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_qfo"))
        .args(args)
        .output()
        .expect("run qfo")
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}\n{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

#[test]
fn full_pipeline() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    for (i, name) in ["10 - ten.wav", "2 - two.wav", "1 - one.wav"]
        .iter()
        .enumerate()
    {
        let mut b = WAV.to_vec();
        let n = b.len();
        b[n - 1] = i as u8;
        fs::write(src.join(name), b).unwrap();
    }
    let queue = t.path().join("queue.json");
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let journal = t.path().join("appdata");

    let o = qfo(&["scan", s(&src), "--out", s(&queue), "--json"]);
    assert!(o.status.success());
    assert_eq!(json(&o)["files"].as_array().unwrap().len(), 3);

    let o = qfo(&["sort", s(&queue)]);
    assert!(o.status.success());
    let text = String::from_utf8_lossy(&o.stdout);
    let order: Vec<&str> = text
        .lines()
        .map(|l| l.split_once(". ").unwrap().1)
        .collect();
    assert_eq!(order, ["1 - one.wav", "2 - two.wav", "10 - ten.wav"]);

    let o = qfo(&[
        "plan",
        s(&queue),
        "--dest",
        s(&dest),
        "--method",
        "both",
        "--json",
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    let names: Vec<String> = json(&o)["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["dest_name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "001 - 1 - one.wav",
            "002 - 2 - two.wav",
            "003 - 10 - ten.wav"
        ]
    );

    let o = qfo(&[
        "transfer",
        s(&queue),
        "--dest",
        s(&dest),
        "--method",
        "both",
        "--journal-dir",
        s(&journal),
        "--playlist",
        "mix",
        "--events",
        "--json",
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(json(&o)["copied"], 3);
    // Events are JSON lines on stderr.
    let events = String::from_utf8_lossy(&o.stderr);
    assert!(events
        .lines()
        .all(|l| serde_json::from_str::<serde_json::Value>(l).is_ok()));
    assert!(events.contains("\"transfer_finished\""));
    assert!(dest.join("mix.m3u8").exists());

    let o = qfo(&["verify", "--journal-dir", s(&journal)]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("OK: contents and order match"));

    // C1-M4: another audio file in the folder is mixed in by players, so
    // verify no longer reports an unqualified match.
    fs::write(dest.join("zz other.wav"), b"x").unwrap();
    let o = qfo(&["verify", "--journal-dir", s(&journal)]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{text}");
    assert!(
        text.contains("but 1 other audio file(s) in this folder are mixed in"),
        "{text}"
    );
    fs::remove_file(dest.join("zz other.wav")).unwrap();

    // Tamper with a file: verify now fails with exit code 1.
    fs::write(dest.join(&names[1]), b"changed").unwrap();
    let o = qfo(&["verify", "--journal-dir", s(&journal), "--json"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(!json(&o)["problems"].as_array().unwrap().is_empty());

    // N4: the journal of an unfinished transfer (nothing copied yet) is
    // never "OK", even though no copied file has a problem.
    let jfile = fs::read_dir(&journal)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "json") && !s(p).contains("manifest"))
        .unwrap();
    let mut j: serde_json::Value = serde_json::from_slice(&fs::read(&jfile).unwrap()).unwrap();
    j["completed"] = false.into();
    for e in j["entries"].as_array_mut().unwrap() {
        e["status"] = "pending".into();
    }
    fs::write(&jfile, serde_json::to_vec(&j).unwrap()).unwrap();
    let o = qfo(&["verify", "--journal-dir", s(&journal)]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(1), "{text}");
    assert!(!text.contains("OK"), "{text}");
    assert!(text.contains("3 file(s) not copied yet"), "{text}");
    assert!(text.contains("0 file(s) checked"), "{text}");
}

#[test]
fn errors_have_codes_and_usage_errors_exit_2() {
    let t = tempfile::tempdir().unwrap();
    let o = qfo(&["transfer"]);
    assert_eq!(o.status.code(), Some(2));
    let o = qfo(&["frobnicate"]);
    assert_eq!(o.status.code(), Some(2));
    let o = qfo(&["scan", "--exec", "x"]);
    assert_eq!(o.status.code(), Some(2));
    // A damaged queue file gives a coded error.
    let q = t.path().join("q.json");
    fs::write(&q, "{not json").unwrap();
    let o = qfo(&["plan", s(&q), "--dest", s(t.path()), "--json"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(json(&o)["error"]["code"], "QFO-E114");
    let o = qfo(&["plan", s(&q), "--dest", s(t.path())]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("QFO-E114"));
    assert!(qfo(&["--version"]).status.success());
}

/// L1: names from disk cannot inject terminal escapes or forge output lines.
#[cfg(unix)]
#[test]
fn hostile_names_are_escaped_in_text_output() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    let evil = "x\u{1b}]0;pwned\u{7}\n  FAKE.wav\u{9b}2J.wav";
    fs::write(src.join(evil), WAV).unwrap();
    let o = qfo(&["scan", s(&src)]);
    assert!(o.status.success());
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "{text:?}"
    );
    // One header line and one file line: nothing forged.
    assert_eq!(text.lines().count(), 2, "{text}");
    let o = qfo(&["scan", s(&src), "--json"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "{text:?}"
    );
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(v["files"][0]["path"].as_str().unwrap().ends_with(evil));
}

/// L5: a closed output pipe (`qfo scan | head`) is not a crash.
#[test]
fn closed_output_pipe_is_not_a_panic() {
    use std::process::Stdio;
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    for i in 0..200 {
        fs::write(
            src.join(format!("{i:03} - a fairly long file name.wav")),
            WAV,
        )
        .unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_qfo"))
        .args(["scan", s(&src), "--no-tags"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let o = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(o.status.code().is_some(), "killed by a signal");
}
