// SPDX-License-Identifier: GPL-2.0-or-later
//! Whole mixer sequences through a stand-in amixer. The stand-in reads `-s`
//! scripts with a port of alsa-utils split_line() and per-row argv exactly as
//! the real tool does, keeps a state file, and can die part way through a batch.
use crate::controls::*;
use crate::process::mixer_rows;
use crate::tests::Tree;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const FAKE: &str = r##"#!/usr/bin/python3 -I
import sys, os, json
here = os.path.abspath(sys.argv[0])
state_path = here + ".state"
cfg = {}
if os.path.exists(here + ".cfg"):
    cfg = json.load(open(here + ".cfg"))
state = json.load(open(state_path)) if os.path.exists(state_path) else {}

def split_line(buf):
    out, i = [], 0
    while True:
        while i < len(buf) and buf[i].isspace(): i += 1
        if i >= len(buf) or buf[i] in "#!": return out
        esc, quote, tok = False, None, ""
        while i < len(buf) and buf[i] != "\n":
            c = buf[i]; i += 1
            if esc: esc = False
            elif c.isspace() and quote is None: break
            elif c == "\\": esc = True; continue
            elif c in "'\"":
                if quote is None: quote = c; continue
                elif quote == c: quote = None; continue
            tok += c
        out.append(tok)

def apply(ident, value):
    if not ident.startswith("name="): sys.exit(2)
    key = ident[5:]
    if key in cfg.get("unknown", []): return
    state[key] = value
    json.dump(state, open(state_path, "w"))

args = sys.argv[1:]
if "-s" in args:
    n = 0
    for line in sys.stdin.read().split("\n"):
        t = split_line(line + "\n")
        if t and t[0] == "cset":
            if n >= cfg.get("die_after", 1 << 30): sys.exit(1)
            apply(t[1], t[2]); n += 1
    sys.exit(0)
i = args.index("cset")
ident, value = args[i + 1], args[i + 2]
if ident.startswith("name='") and ident.endswith("'"):
    ident = "name=" + ident[6:-1]
apply(ident, value)
"##;

fn fake(tree: &Tree, name: &str, cfg: &str) -> String {
    tree.file(name, FAKE);
    let path = tree.path().join(name);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !cfg.is_empty() {
        tree.file(&format!("{name}.cfg"), cfg);
    }
    path.to_str().unwrap().to_owned()
}

fn state(exe: &str) -> std::collections::BTreeMap<String, String> {
    let p = format!("{exe}.state");
    if !Path::new(&p).exists() {
        return Default::default();
    }
    serde_json_lite(&std::fs::read_to_string(p).unwrap())
}

// The state file is a flat JSON object of strings; parse it without a crate.
fn serde_json_lite(text: &str) -> std::collections::BTreeMap<String, String> {
    let out = std::process::Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-c",
            "import sys,json\nfor k,v in sorted(json.load(sys.stdin).items()): print(k+'\\t'+v)",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(text.as_bytes())?;
            c.wait_with_output()
        })
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| {
            let (k, v) = l.split_once('\t').unwrap();
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

fn sequence(local: Local, headset_mic: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    rows.extend_from_slice(OFF);
    rows.extend_from_slice(MIC);
    rows.extend_from_slice(local.rows());
    let r = Route::new(local, headset_mic);
    rows.extend_from_slice(r.mic());
    rows.extend_from_slice(OUT_OFF);
    rows
}

/// Reference: the old behaviour, one process per row (strict never batches).
fn reference(rows: &[Row]) -> std::collections::BTreeMap<String, String> {
    let t = Tree::new();
    let exe = fake(&t, "ref", "");
    mixer_rows(&exe, rows, true).unwrap();
    state(&exe)
}

#[test]
fn start_and_stop_sequences_equal_the_per_row_path() {
    for (local, mic) in [
        (Local::Earpiece, false),
        (Local::Speaker, false),
        (Local::Headset, true),
    ] {
        let rows = sequence(local, mic);
        let t = Tree::new();
        let exe = fake(&t, "batch", "");
        mixer_rows(&exe, &rows, false).unwrap();
        assert_eq!(state(&exe), reference(&rows), "{local:?}");
    }
}

#[test]
fn failure_part_way_through_the_batch_ends_in_the_old_state() {
    let rows = sequence(Local::Headset, true);
    let want = reference(&rows);
    for die in [0, 1, 7, rows.len() - 1] {
        let t = Tree::new();
        let exe = fake(&t, "batch", &format!("{{\"die_after\": {die}}}"));
        mixer_rows(&exe, &rows, false).unwrap();
        assert_eq!(state(&exe), want, "die_after={die}");
    }
}

#[test]
fn cyrillic_and_quotes_end_in_the_old_state() {
    let rows: Vec<Row> = vec![
        ("Гучність слухавки", "Голосовий тракт"),
        ("Mic 'A' Switch", "on"),
        ("Say \"hi\" Mux", "Open"),
        ("Back\\slash", "x y"),
        ("Plain Mux", "Voice Playback"),
    ];
    // A quote, a double quote or a backslash cannot be written exactly in a
    // script, so the whole call uses the per-row path.
    assert!(mixer_script(&rows).is_none());
    let t = Tree::new();
    let exe = fake(&t, "batch", "");
    mixer_rows(&exe, &rows, false).unwrap();
    assert_eq!(state(&exe), reference(&rows));
    // Cyrillic alone is batched and read back as the same names and values.
    let cy: Vec<Row> = vec![
        ("Гучність слухавки", "Голосовий тракт"),
        ("Режим Mux", "Тиша і шум"),
    ];
    assert!(mixer_script(&cy).is_some());
    let t = Tree::new();
    let exe = fake(&t, "b2", "");
    mixer_rows(&exe, &cy, false).unwrap();
    assert_eq!(state(&exe), reference(&cy));
    assert_eq!(
        state(&exe).get("Режим Mux").map(String::as_str),
        Some("Тиша і шум")
    );
}

#[test]
fn strict_calls_never_batch_and_report_a_refusal() {
    let t = Tree::new();
    let exe = fake(&t, "s", "");
    t.file("s.cfg", "{\"die_after\": 0}");
    // The per-row path ignores die_after (batch only), so strict still applies.
    mixer_rows(&exe, &[("A Mux", "on"), ("B Mux", "off")], true).unwrap();
    assert_eq!(state(&exe).len(), 2);
    assert!(mixer_rows("/nonexistent/amixer", &[("A", "on")], true).is_err());
    assert!(mixer_rows("/nonexistent/amixer", &[("A", "on"), ("B", "on")], false).is_ok());
}
