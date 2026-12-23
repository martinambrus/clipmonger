//! Importing an export: it merges, and takes a hostile file safely.

use std::collections::BTreeMap;
use std::io::{Cursor, Write as _};
use std::path::PathBuf;

use clipmonger_core::store::Store;
use clipmonger_core::transfer::export::{export, ExportOptions, Permanents};
use clipmonger_core::transfer::import::{apply, plan, stage, HotkeyProblem, Refusal};
use clipmonger_core::transfer::record::{base64_encode, Cap};
use clipmonger_core::transfer::source::FileSource;
use clipmonger_core::transfer::TransferError;
use zip::write::{SimpleFileOptions, ZipWriter};

mod transfer_rig;

use transfer_rig::*;

fn line(text: &str, used: i64) -> String {
    format!(r#"{{"text":"{text}","created_ms":{used},"used_ms":{used}}}"#)
}

fn lines(list: &[String]) -> String {
    list.join("\n") + "\n"
}

fn png(shade: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 2, 2);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[shade; 4]).unwrap();
    writer.finish().unwrap();
    out
}

fn png_line(shade: u8, used: i64) -> String {
    format!(
        r#"{{"used_ms":{used},"formats":{{"image/png":"{}"}}}}"#,
        base64_encode(&png(shade))
    )
}

fn large(seed: char) -> String {
    std::iter::repeat_n(seed, INLINE + 100).collect()
}

fn exported(from: &Profile, name: &str) -> PathBuf {
    let target = from.path(name);
    let options = ExportOptions {
        history: true,
        permanents: Permanents::All,
        sources: true,
        ..ExportOptions::default()
    };
    export(&from.store, &target, &options, &mut |_, _| true).unwrap();
    target
}

#[test]
fn a_round_trip_into_an_empty_store_and_again() {
    let from = profile("from");
    let text = from.add(1_000, &[(UTF8, b"hello"), ("text/html", b"<b>hello</b>")]);
    from.add(2_000, &[("image/png", &png(7))]);
    let big = from.text(3_000, &large('x'));
    from.store.set_pinned(text, true).unwrap();
    from.db()
        .execute(
            "INSERT INTO clip_extras(clip_id, title) VALUES(?1, 'Greeting')",
            [text.to_string()],
        )
        .unwrap();
    from.store.create_perm_group("Empty").unwrap();
    from.store
        .create_permanent("Work", "sig", Some("ctrl+alt+1"), "Regards")
        .unwrap();
    let file = exported(&from, "all.zip");

    let to = profile("to");
    let summary = rules().import(&to, &file);
    assert_eq!(summary.history.new, 3);
    assert_eq!(summary.permanents.new, 1);
    assert!(summary.new_groups.items.contains(&"Empty".to_string()));
    assert!(summary.lines_refused.is_empty(), "{summary:?}");

    let (was, is) = (from.clips(), to.clips());
    assert_eq!(is.len(), 3);
    for (old, new) in was.iter().zip(&is) {
        assert_ne!(old.id, new.id);
        assert_eq!(new.content_hash, old.content_hash);
        assert_eq!(new.created_ms, old.created_ms);
        assert_eq!(new.last_used_ms, old.last_used_ms);
        assert_eq!(new.pinned, old.pinned);
        assert_eq!(new.bytes_total, old.bytes_total);
        let get = |p: &Profile, id| {
            let mut payloads = p.store.get_clip(id).unwrap().unwrap().1;
            payloads.sort();
            payloads
        };
        assert_eq!(get(&to, new.id), get(&from, old.id));
    }
    assert_eq!(is[0].preview, large('x')[..200]);
    assert_eq!(is[2].preview, "hello");
    assert_eq!(is[2].search_text, "hello");
    assert_eq!(to.store.clip_title(is[2].id).unwrap(), "Greeting");
    assert_eq!(to.store.search("hello").unwrap().len(), 1);
    assert_eq!(to.store.get_clip(big).unwrap(), None);
    let permanents = to.store.list_permanents(None).unwrap();
    assert_eq!(permanents.len(), 1);
    assert_eq!(permanents[0].group, "Work");
    assert_eq!(permanents[0].name, "sig");
    assert_eq!(permanents[0].hotkey.as_deref(), Some("ctrl+alt+1"));
    assert_eq!(permanents[0].body, "Regards");
    let groups: Vec<String> = to
        .store
        .list_perm_groups()
        .unwrap()
        .into_iter()
        .map(|g| g.name)
        .collect();
    assert!(groups.contains(&"Empty".to_string()));

    let before = to.snapshot();
    let again = rules().import(&to, &file);
    assert_eq!((again.history.new, again.history.duplicate), (0, 3));
    assert_eq!((again.permanents.new, again.permanents.duplicate), (0, 1));
    assert_eq!(again.new_groups.count, 0);
    assert_eq!(to.snapshot(), before);
}

#[test]
fn clips_already_there_are_not_added() {
    let to = profile("dup");
    to.text(1_000, "oldest");
    // Far past the window capture compares.
    for i in 0..150 {
        to.text(2_000 + i, &format!("filler {i}"));
    }
    let legacy = to.text(3_000, "legacy");
    to.db()
        .execute(
            "UPDATE clips SET content_hash='0123456789abcdef' WHERE id=?1",
            [legacy.to_string()],
        )
        .unwrap();
    let before = to.snapshot();
    let file = to.file(
        "in.jsonl",
        lines(&[
            line("oldest", 9),
            line("legacy", 9),
            line("twice", 10),
            line("twice", 11),
            r#"{"formats":{"text/plain":"b2xkZXN0"}}"#.to_string(),
        ]),
    );
    let summary = rules().import(&to, &file);
    assert_eq!((summary.history.new, summary.history.duplicate), (1, 4));
    let after = to.snapshot();
    for row in before.0 {
        assert!(
            after.0.contains(&row) || row.starts_with("clips_fts_"),
            "{row}"
        );
    }
}

#[test]
fn a_deleted_clip_stays_deleted_for_seven_days() {
    let to = profile("deleted");
    let recent = to.text(1_000, "recent");
    let old = to.text(2_000, "old");
    let legacy = to.text(3_000, "legacy");
    to.db()
        .execute(
            "UPDATE clips SET content_hash=?2 WHERE id=?1",
            [
                legacy.to_string(),
                clipmonger_core::hash::legacy_content_hash(&payloads(&[(UTF8, b"legacy")])),
            ],
        )
        .unwrap();
    for id in [recent, old, legacy] {
        to.store.soft_delete(id).unwrap();
    }
    to.db()
        .execute(
            "UPDATE tombstones SET deleted_ms=?2 WHERE clip_id=?1",
            rusqlite::params![old.to_string(), now() - 8 * DAY],
        )
        .unwrap();
    let file = to.file(
        "in.jsonl",
        lines(&[line("recent", 1), line("old", 2), line("legacy", 3)]),
    );
    let summary = rules().import(&to, &file);
    assert_eq!((summary.history.new, summary.history.deleted), (1, 2));
    assert_eq!(to.texts(), ["old"]);
}

#[test]
fn history_takes_the_newest_that_fit_the_count() {
    let to = profile("count");
    let t = now();
    to.text(t - 10, "local");
    let file = to.file(
        "in.jsonl",
        lines(&[
            line("c", t - 3_000),
            line("a", t - 1_000),
            line("d", t - 4_000),
            line("b", t - 2_000),
            format!(r#"{{"text":"kept","pinned":true,"used_ms":{}}}"#, t - 9_000),
        ]),
    );
    let mut rules = rules();
    rules.limits.max_items = 3;
    let summary = rules.import(&to, &file);
    assert_eq!(summary.history.new, 3);
    assert_eq!(summary.history.refused[&Refusal::HistoryLimit], 2);
    assert_eq!(to.texts(), ["local", "a", "b", "kept"]);
}

#[test]
fn pictures_have_their_own_count() {
    let to = profile("images");
    let t = now();
    to.add(t - 10, &[("image/png", &png(1))]);
    to.text(t - 20, "local");
    let file = to.file(
        "in.jsonl",
        lines(&[
            png_line(2, t - 100),
            png_line(3, t - 200),
            line("a", t - 300),
            line("b", t - 400),
        ]),
    );
    let mut rules = rules();
    rules.limits.max_items = 2;
    rules.limits.max_images = 2;
    let summary = rules.import(&to, &file);
    assert_eq!(summary.history.new, 2);
    assert_eq!(summary.history.refused[&Refusal::HistoryLimit], 2);
    assert_eq!(to.clips().len(), 4);
    assert!(to.texts().contains(&"a".to_string()));
}

#[test]
fn imports_stay_within_the_bytes_that_pinned_clips_leave() {
    let to = profile("bytes");
    let t = now();
    let pinned = to.text(t - 10, &"p".repeat(60));
    to.store.set_pinned(pinned, true).unwrap();
    let file = to.file(
        "in.jsonl",
        lines(&[
            format!(
                r#"{{"text":"{}","pinned":true,"used_ms":{}}}"#,
                "q".repeat(30),
                t - 50
            ),
            line(&"big".repeat(20), t - 100),
            line("fits", t - 200),
            line("nope nope nope", t - 300),
        ]),
    );
    let mut rules = rules();
    rules.limits.max_store_bytes = 100;
    let summary = rules.import(&to, &file);
    assert_eq!(summary.history.new, 2);
    assert_eq!(summary.history.refused[&Refusal::HistoryLimit], 2);
    assert_eq!(to.clips().iter().map(|c| c.bytes_total).sum::<u64>(), 94);
}

#[test]
fn unpinned_clips_past_the_age_limit_are_refused() {
    let to = profile("age");
    let t = now();
    let file = to.file(
        "in.jsonl",
        lines(&[
            line("young", t - DAY),
            line("aged", t - 40 * DAY),
            format!(
                r#"{{"text":"pinned","pinned":true,"used_ms":{}}}"#,
                t - 40 * DAY
            ),
        ]),
    );
    let mut rules = rules();
    rules.limits.max_age_days = 30;
    let summary = rules.import(&to, &file);
    assert_eq!(summary.history.new, 2);
    assert_eq!(summary.history.refused[&Refusal::HistoryLimit], 1);
}

#[test]
fn imports_are_never_newer_than_the_newest_local_clip() {
    let to = profile("newest");
    let t = now();
    to.text(t - 1_000, "local");
    let file = to.file(
        "in.jsonl",
        lines(&[
            line("far future", t + 100 * DAY),
            line("after", t - 500),
            line("same", t - 1_000),
            line("just below", t - 1_001),
            line("well below", t - 90_000),
        ]),
    );
    rules().import(&to, &file);
    let clips = to.clips();
    assert_eq!(
        to.texts(),
        [
            "local",
            "far future",
            "after",
            "same",
            "just below",
            "well below"
        ]
    );
    assert_eq!(clips[0].last_used_ms, t - 1_000);
    assert!(clips[1..].iter().all(|c| c.last_used_ms < t - 1_000));
    assert!(clips[1].created_ms <= now());
    assert_eq!(clips[5].last_used_ms, t - 90_000);

    // With nothing local the times are kept.
    let empty = profile("newest-empty");
    let file = empty.file("in.jsonl", lines(&[line("a", t - 5), line("b", t - 5)]));
    rules().import(&empty, &file);
    assert!(empty.clips().iter().all(|c| c.last_used_ms == t - 5));
}

#[test]
fn times_ahead_of_the_clock_keep_their_order() {
    let t = now();
    let ahead = lines(&[
        line("far", t + 100 * DAY),
        line("near", t + DAY),
        line("past", t - 500),
    ]);
    for local in [false, true] {
        let to = profile("ahead");
        if local {
            to.text(t + 200 * DAY, "local");
        }
        rules().import(&to, &to.file("in.jsonl", &ahead));
        let skip = usize::from(local);
        assert_eq!(to.texts()[skip..], ["far", "near", "past"], "{local}");
        let clips = to.clips();
        assert!(clips[skip..].iter().all(|c| c.last_used_ms <= now()));
        assert_eq!(clips[skip + 2].last_used_ms, t - 500);
    }
}

#[test]
fn a_run_of_blank_lines_can_be_cancelled() {
    let to = profile("blank-cancel");
    let file = to.file(
        "in.jsonl",
        format!("{{\"text\":\"a\"}}\n{}", " \n".repeat(5_000)),
    );
    let mut asked = 0;
    let result = rules().with(|policy| {
        plan(&to.store, &FileSource::new(&file), policy, &mut |_, _| {
            asked += 1;
            asked < 100
        })
    });
    assert!(
        matches!(result, Err(TransferError::Cancelled)),
        "{result:?}"
    );
}

#[test]
fn records_pass_what_capture_would_refuse() {
    let to = profile("filters");
    let b64 = |text: &str| base64_encode(text.as_bytes());
    let file = to.file(
        "in.jsonl",
        lines(&[
            r#"{"text":"secret 123"}"#.to_string(),
            format!(
                r#"{{"text":"a","formats":{{"text/html":"{}","x-os/thing":"{}"}}}}"#,
                b64("<i>secret 456</i>"),
                b64("native")
            ),
            r#"{"text":"by banned","source_app":"banned"}"#.to_string(),
            format!(
                r#"{{"text":"trimmed","source_app":"no-html","formats":{{"text/html":"{}"}}}}"#,
                b64("<i>x</i>")
            ),
            format!(r#"{{"text":"{}"}}"#, "l".repeat(200)),
            format!(
                r#"{{"text":"limited","formats":{{"text/html":"{}","x-os/n":"{}"}}}}"#,
                b64(&"h".repeat(50)),
                b64("n")
            ),
            r#"{"formats":{"application/x-other":"eA=="}}"#.to_string(),
            r#"{"formats":{}}"#.to_string(),
        ]),
    );
    let mut rules = rules();
    rules.ignore = vec![r"secret \d+".to_string()];
    rules.monitor.max_bytes = 100;
    rules.monitor.format_limits = BTreeMap::from([("html".to_string(), 20)]);
    rules.drop_source = true;
    let summary = rules.import(&to, &file);
    let refused = &summary.history.refused;
    assert_eq!(refused[&Refusal::IgnorePattern], 2);
    assert_eq!(refused[&Refusal::Rule("banned program")], 1);
    assert_eq!(refused[&Refusal::NotAllowed], 3);
    assert_eq!(summary.history.new, 2);
    let clips = to.clips();
    for clip in &clips {
        assert_eq!(clip.formats, [UTF8], "{}", clip.preview);
        assert_eq!(clip.source_app, None);
    }
}

#[test]
fn permanents_are_merged_by_group_name_and_text() {
    let to = profile("permanents");
    to.store
        .create_permanent("G", "a", Some("Ctrl+Alt+1"), "one")
        .unwrap();
    to.store.create_permanent("G", "b", None, "two").unwrap();
    to.store
        .create_permanent("G", "b (2)", None, "three")
        .unwrap();
    let p = |name: &str, hotkey: &str, text: &str| {
        format!(
            r#"{{"type":"permanent","group":"G","name":"{name}","hotkey":"{hotkey}","text":"{text}"}}"#
        )
    };
    let long = "n".repeat(200);
    let file = to.file(
        "in.jsonl",
        lines(&[
            p("a", "ctrl+alt+1", "one"),
            p("a", "alt+ctrl+1", "other"),
            p("b", "", "three"),
            p("b", "", "four"),
            p("b", "", "four"),
            p("new", "ctrl+alt+2", "x"),
            p("taken", "Alt+Ctrl+2", "x"),
            p("reserved", "super+p", "x"),
            p("broken", "nonsense", "x"),
            p(&long, "", "x"),
            p(&long, "", "y"),
            p("", "", "x"),
            p("empty", "", ""),
            r#"{"type":"group","name":"Fresh"}"#.to_string(),
            r#"{"type":"group","name":" \t "}"#.to_string(),
            r#"{"type":"permanent","group":"Ta\tb","name":"n","text":"x"}"#.to_string(),
        ]),
    );
    let mut rules = rules();
    rules.reserved = vec!["Super+P".to_string()];
    let summary = rules.import(&to, &file);
    let counts = &summary.permanents;
    assert_eq!((counts.new, counts.duplicate), (9, 3));
    assert_eq!(counts.refused[&Refusal::Invalid], 3);
    let renamed: Vec<(&str, &str)> = summary
        .renamed
        .items
        .iter()
        .map(|r| (r.from.as_str(), r.to.as_str()))
        .collect();
    let cut = format!("{} (2)", "n".repeat(196));
    assert_eq!(
        renamed,
        [
            ("a", "a (2)"),
            ("b", "b (3)"),
            (long.as_str(), cut.as_str())
        ]
    );
    let dropped: Vec<(&str, HotkeyProblem)> = summary
        .hotkeys_dropped
        .items
        .iter()
        .map(|d| (d.name.as_str(), d.why))
        .collect();
    assert_eq!(
        dropped,
        [
            ("a (2)", HotkeyProblem::InUse),
            ("taken", HotkeyProblem::InUse),
            ("reserved", HotkeyProblem::InUse),
            ("broken", HotkeyProblem::Invalid),
        ]
    );
    assert_eq!(summary.new_groups.items, ["Fresh", "Ta b"]);
    assert_eq!(to.store.list_permanents(None).unwrap().len(), 12);
    let again = rules.import(&to, &file);
    assert_eq!((again.permanents.new, again.permanents.duplicate), (0, 12));
}

#[test]
fn settings_are_returned_and_unknown_things_named() {
    let to = profile("unknown");
    let manifest = "format='clipmonger-export'\nformat_version=1\nlater='x'\n";
    let file = to.file(
        "in.zip",
        zip_of(&[
            ("manifest.toml", manifest),
            (
                "history.jsonl",
                "\u{feff}{\"text\":\"a\",\"colour\":\"SECRET\"}\r\n\r\n{\"type\":\"SECRET\"}\n",
            ),
            ("settings.toml", "[history]\nmax_items = 1\n"),
        ]),
    );
    let summary = rules().import(&to, &file);
    assert_eq!(summary.history.new, 1);
    assert_eq!(summary.unknown_fields, ["colour", "later"]);
    assert_eq!(summary.unknown_types, 1);
    assert_eq!(
        summary.settings.as_deref(),
        Some("[history]\nmax_items = 1\n")
    );
    assert!(!format!("{summary:?}").contains("SECRET"));
}

fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

const MANIFEST: &str = "format='clipmonger-export'\nformat_version=1\n";

/// Set the size the central directory declares for the entry `name`.
fn declare(mut zip: Vec<u8>, name: &str, size: u32) -> Vec<u8> {
    let at = (0..zip.len() - 46)
        .find(|&i| {
            zip[i..].starts_with(b"PK\x01\x02") && zip[i + 46..].starts_with(name.as_bytes())
        })
        .unwrap();
    zip[at + 24..at + 28].copy_from_slice(&size.to_le_bytes());
    zip
}

/// A good manifest, and whatever `add` puts in as the history.
fn zip_with_history(
    add: impl FnOnce(&mut ZipWriter<Cursor<Vec<u8>>>) -> zip::result::ZipResult<()>,
) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("manifest.toml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(MANIFEST.as_bytes()).unwrap();
    add(&mut zip).unwrap();
    zip.finish().unwrap().into_inner()
}

type Expected<'a> = &'a dyn Fn(&TransferError) -> bool;

#[test]
fn hostile_archives_are_refused_whole() {
    let to = profile("zip");
    let before = to.snapshot();
    let history = "{\"text\":\"SECRET\"}\n";
    let with = |name: &str| {
        zip_of(&[
            ("manifest.toml", MANIFEST),
            ("history.jsonl", history),
            (name, "x"),
        ])
    };
    let symlink = zip_with_history(|zip| {
        zip.add_symlink("history.jsonl", "/etc/passwd", SimpleFileOptions::default())
    });
    let folder =
        zip_with_history(|zip| zip.add_directory("history.jsonl", SimpleFileOptions::default()));
    let many: Vec<String> = (0..9).map(|i| format!("e{i}")).collect();
    let many = zip_of(&many.iter().map(|n| (n.as_str(), "x")).collect::<Vec<_>>());
    let good = zip_of(&[("manifest.toml", MANIFEST), ("history.jsonl", history)]);
    let bad = |e: &TransferError| matches!(e, TransferError::BadFile(_));
    let core = |e: &TransferError| matches!(e, TransferError::Core(_));
    let not = |e: &TransferError| matches!(e, TransferError::NotAnExport);
    let newer = |e: &TransferError| matches!(e, TransferError::NewerFormat);
    let cases: Vec<(&str, Vec<u8>, Expected<'_>)> = vec![
        ("traversal", with("../evil"), &core),
        ("absolute", with("/etc/evil"), &core),
        ("drive", with("C:\\evil"), &core),
        ("symlink", symlink, &core),
        ("unknown entry", with("extra.txt"), &bad),
        ("nested", with("a/history.jsonl"), &bad),
        ("folder", folder, &bad),
        ("too many", many, &bad),
        (
            "declared oversize",
            declare(good.clone(), "history.jsonl", 0x7000_0000),
            &core,
        ),
        (
            "actual oversize",
            declare(good.clone(), "history.jsonl", 5),
            &bad,
        ),
        ("truncated", good[..good.len() - 30].to_vec(), &bad),
        (
            "backup",
            zip_of(&[
                ("manifest.toml", "schema_version=1"),
                ("clipstore.sqlite3", "x"),
            ]),
            &|e| matches!(e, TransferError::IsBackup),
        ),
        ("no manifest", zip_of(&[("history.jsonl", history)]), &not),
        (
            "other manifest",
            zip_of(&[("manifest.toml", "format='other'\nformat_version=1")]),
            &not,
        ),
        (
            "newer manifest",
            zip_of(&[(
                "manifest.toml",
                "format='clipmonger-export'\nformat_version=2",
            )]),
            &newer,
        ),
        (
            "newer record",
            zip_of(&[
                ("manifest.toml", MANIFEST),
                (
                    "history.jsonl",
                    "{\"text\":\"a\"}\n{\"v\":2,\"text\":\"SECRET\"}\n",
                ),
            ]),
            &newer,
        ),
        ("newer line", b"{\"v\":2}\n".to_vec(), &newer),
        ("not lines", b"SECRET\n{\"text\":\"a\"}\n".to_vec(), &not),
        ("gzip", b"\x1f\x8b\x08\x00".to_vec(), &not),
    ];
    for (name, content, expected) in cases {
        let file = to.file("hostile", content);
        let error = rules().try_plan(&to, &file).expect_err(name);
        assert!(expected(&error), "{name}: {error:?}");
        assert!(!format!("{error} {error:?}").contains("SECRET"), "{name}");
    }
    assert!(!to.path("evil").exists());
    assert!(rules().try_plan(&to, &to.path("")).is_err());
    assert_eq!(to.snapshot(), before);
    // The archive the cases were made from is good.
    let file = to.file("good.zip", good);
    assert_eq!(rules().plan(&to, &file).history.new, 1);
}

#[test]
fn a_bad_record_is_counted_and_the_rest_imported() {
    let to = profile("records");
    let formats: Vec<String> = (0..33).map(|i| format!("\"a/{i}\":\"\"")).collect();
    let mut content = lines(&[
        line("good", 1),
        format!(r#"{{"formats":{{{}}}}}"#, formats.join(",")),
        r#"{"formats":{"text/html":"SECRET!"}}"#.to_string(),
        format!(r#"{{"title":"{}","text":"a"}}"#, "t".repeat(201)),
        "{SECRET".to_string(),
        "SECRET".to_string(),
    ])
    .into_bytes();
    content.extend_from_slice(b"{\"text\":\"\xff\"}\n");
    content.extend(std::iter::repeat_n(b'x', 128 * 1024 * 1024 + 10));
    content.extend_from_slice(b"\n{\"text\":\"last\"}");
    let file = to.file("in.jsonl", content);
    let summary = rules().import(&to, &file);
    assert_eq!(summary.history.new, 2);
    let refused = &summary.lines_refused;
    assert_eq!(refused[&Refusal::OverCap(Cap::Formats)], 1);
    assert_eq!(refused[&Refusal::OverCap(Cap::Title)], 1);
    assert_eq!(refused[&Refusal::OverCap(Cap::Line)], 1);
    assert_eq!(refused[&Refusal::Invalid], 4);
    assert!(!format!("{summary:?}").contains("SECRET"));
}

#[test]
fn a_file_with_too_many_records_is_refused() {
    let to = profile("many");
    let file = to.file("in.jsonl", "{}\n".repeat(200_001));
    assert!(matches!(
        rules().try_plan(&to, &file),
        Err(TransferError::BadFile(_))
    ));
}

/// A store with something of each kind in it, and a file that adds large and
/// small clips and permanents.
fn failure_setup(tag: &str) -> (Profile, PathBuf) {
    let to = profile(tag);
    to.text(1_000, "local");
    to.text(2_000, &large('l'));
    to.store.create_permanent("G", "a", None, "one").unwrap();
    let mut list = vec![
        r#"{"type":"permanent","group":"New","name":"n","text":"x"}"#.to_string(),
        r#"{"text":"titled","title":"T","formats":{"text/uri-list":"ZmlsZTovLy9hL2I="}}"#
            .to_string(),
        line(&large('a'), 10),
        line(&large('l'), 11),
        line("small", 12),
        line(&large('b'), 13),
    ];
    list.extend((0..50).map(|i| line(&format!("more {i}"), 100 + i)));
    let file = to.file("in.jsonl", lines(&list));
    (to, file)
}

fn assert_clean_after_reopen(to: Profile, before: &(Vec<String>, BTreeMap<String, Vec<u8>>)) {
    let Profile { store, dir } = to;
    drop(store);
    let store = Store::open(&dir.0.join("profile")).unwrap();
    let to = Profile { store, dir };
    assert_eq!(to.blobs(), before.1);
    assert_eq!(to.intents(), 0);
    assert_eq!(to.clips().len(), 2);
}

#[test]
fn a_failing_write_leaves_the_store_as_it_was() {
    let (to, file) = failure_setup("fail");
    let planned = rules().plan(&to, &file);
    assert_eq!(planned.history.new, 54);
    to.db()
        .execute_batch(
            "CREATE TRIGGER fail_late BEFORE INSERT ON clips \
             WHEN (SELECT COUNT(*) FROM clips) >= 30 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let before = to.snapshot();
    let source = FileSource::new(&file);
    let error = rules().with(|policy| {
        apply(&to.store, &source, &planned.digest, policy, &mut |_, _| {
            true
        })
    });
    assert!(matches!(error, Err(TransferError::Core(_))), "{error:?}");
    assert_eq!(to.snapshot(), before);
    assert_clean_after_reopen(to, &before);
}

#[test]
fn a_cancel_at_any_point_leaves_the_store_as_it_was() {
    let (to, file) = failure_setup("cancel");
    let planned = rules().plan(&to, &file);
    let before = to.snapshot();
    let source = FileSource::new(&file);
    let mut calls = 0;
    rules()
        .with(|policy| {
            stage(&to.store, &source, &planned.digest, policy, &mut |_, _| {
                calls += 1;
                true
            })
        })
        .map(drop)
        .unwrap();
    assert!(calls > 0);
    // A staged import that is never committed.
    assert_eq!(to.snapshot(), before);
    let mut commits = 0;
    for stop_at in [1, 2, calls / 2, calls] {
        let mut seen = 0;
        let result = rules().with(|policy| {
            apply(&to.store, &source, &planned.digest, policy, &mut |_, _| {
                seen += 1;
                seen != stop_at
            })
        });
        assert!(matches!(result, Err(TransferError::Cancelled)), "{stop_at}");
        assert_eq!(to.snapshot(), before, "{stop_at}");
    }
    // Cancelled during the commit, after rows are in.
    for stop_at in [3, 40, u64::MAX] {
        let staged = rules()
            .with(|policy| {
                stage(&to.store, &source, &planned.digest, policy, &mut |_, _| {
                    true
                })
            })
            .unwrap();
        assert!(to.blobs().len() > before.1.len(), "large items are written");
        let result = rules().with(|policy| {
            staged.commit(policy, &mut |done, total| {
                commits += 1;
                // The last call comes just before the commit.
                done < stop_at.min(total)
            })
        });
        assert!(matches!(result, Err(TransferError::Cancelled)), "{stop_at}");
        assert_eq!(to.snapshot(), before, "{stop_at}");
    }
    assert!(commits > 40);
    assert_clean_after_reopen(to, &before);
}

#[test]
fn a_changed_file_is_refused() {
    let (to, file) = failure_setup("changed");
    let planned = rules().plan(&to, &file);
    let content = std::fs::read_to_string(&file).unwrap();
    let before = to.snapshot();
    let source = FileSource::new(&file);
    std::fs::write(&file, content.replace("small", "other")).unwrap();
    let result = rules().with(|policy| {
        apply(&to.store, &source, &planned.digest, policy, &mut |_, _| {
            true
        })
    });
    assert!(matches!(result, Err(TransferError::Changed)), "{result:?}");
    assert_eq!(to.snapshot(), before);
    // Changed between the two halves of the apply, or gone short.
    for changed in [
        content.replace("more 49", "evil 49"),
        content.replace(&line("more 49", 149), ""),
        content.clone() + &line("extra", 1) + "\n",
    ] {
        std::fs::write(&file, &content).unwrap();
        let staged = rules()
            .with(|policy| {
                stage(&to.store, &source, &planned.digest, policy, &mut |_, _| {
                    true
                })
            })
            .unwrap();
        std::fs::write(&file, changed).unwrap();
        let result = rules().with(|policy| staged.commit(policy, &mut |_, _| true));
        assert!(matches!(result, Err(TransferError::Changed)), "{result:?}");
        assert_eq!(to.snapshot(), before);
    }
}

#[test]
fn what_happens_between_plan_and_commit_is_honoured() {
    let to = profile("between");
    to.text(1_000, "local");
    let gone = to.text(500, "gone");
    let t = now();
    let file = to.file(
        "in.jsonl",
        lines(&[
            line("copied meanwhile", 1),
            line("gone", 2),
            line(&large('z'), 3),
            line("plain", 4),
            r#"{"type":"permanent","group":"G","name":"n","hotkey":"ctrl+1","text":"x"}"#
                .to_string(),
        ]),
    );
    let source = FileSource::new(&file);
    let mut rules = rules();
    rules.limits.max_items = 6;
    let planned = rules.plan(&to, &file);
    let staged = rules
        .with(|policy| {
            stage(&to.store, &source, &planned.digest, policy, &mut |_, _| {
                true
            })
        })
        .unwrap();
    to.text(t, "copied meanwhile");
    to.text(t + 1, &large('z'));
    to.store.soft_delete(gone).unwrap();
    to.store
        .create_permanent("G", "n", Some("CTRL+1"), "y")
        .unwrap();
    let done = rules
        .with(|policy| staged.commit(policy, &mut |_, _| true))
        .unwrap();
    assert_eq!(
        (
            done.history.new,
            done.history.duplicate,
            done.history.deleted
        ),
        (1, 2, 1)
    );
    assert_eq!(done.renamed.items[0].to, "n (2)");
    assert_eq!(done.hotkeys_dropped.count, 1);
    assert_eq!(to.intents(), 0);
    assert_eq!(to.store.enforce_retention(&rules.limits).unwrap(), 0);
    assert_eq!(to.clips().len(), 4);
    to.store.integrity_full().unwrap();
}

/// Peak resident memory of this process, in KiB.
fn peak_rss() -> String {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with("VmHWM"))
        .unwrap_or("VmHWM: unknown")
        .to_string()
}

#[test]
#[ignore = "takes a while: run it for its timings"]
fn ten_thousand_clips() {
    let to = profile("10k");
    let file = to.path("in.jsonl");
    {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&file).unwrap());
        for i in 0..10_000 {
            let text = if i % 1_000 == 0 {
                format!("{i} {}", large('q'))
            } else {
                format!("clip number {i} {}", "lorem ipsum ".repeat(i % 40))
            };
            writeln!(out, "{}", line(&text, 1_000 + i64::try_from(i).unwrap())).unwrap();
        }
    }
    let source = FileSource::new(&file);
    let rules = rules();
    for run in ["into an empty store", "again"] {
        let start = std::time::Instant::now();
        let planned = rules.plan(&to, &file);
        let planning = start.elapsed();
        let start = std::time::Instant::now();
        let staged = rules
            .with(|policy| {
                stage(&to.store, &source, &planned.digest, policy, &mut |_, _| {
                    true
                })
            })
            .unwrap();
        let staging = start.elapsed();
        let start = std::time::Instant::now();
        let done = rules
            .with(|policy| staged.commit(policy, &mut |_, _| true))
            .unwrap();
        let commit = start.elapsed();
        println!(
            "{run}: new {} duplicate {}; plan {planning:?}, stage {staging:?}, commit {commit:?}; {}",
            done.history.new,
            done.history.duplicate,
            peak_rss()
        );
    }
    assert_eq!(to.clips().len(), 10_000);
}

/// The names of the store's permanent groups.
fn groups(of: &Profile) -> Vec<String> {
    let listed = of.store.list_perm_groups().unwrap();
    listed.into_iter().map(|g| g.name).collect()
}

#[test]
fn an_import_leaves_at_most_a_thousand_groups() {
    let to = profile("groups");
    to.store.create_permanent("Mine", "a", None, "one").unwrap();
    let room = 1000 - groups(&to).len();
    let mut list: Vec<String> = (0..room + 5)
        .map(|i| format!(r#"{{"type":"group","name":"g{i}"}}"#))
        .collect();
    list.extend(
        ["Extra", "Mine", "g0"]
            .map(|g| format!(r#"{{"type":"permanent","group":"{g}","name":"n","text":"t"}}"#)),
    );
    let file = to.file("in.jsonl", lines(&list));
    let done = rules().import(&to, &file);
    assert_eq!(groups(&to).len(), 1000);
    // Five group records and the clip for a sixth new group.
    assert_eq!(done.permanents.refused.values().sum::<u64>(), 6, "{done:?}");
    assert_eq!(done.permanents.new, 2, "existing groups still take clips");
    assert_eq!(done.new_groups.count, room as u64);
}

#[test]
fn a_file_with_too_many_blank_lines_is_refused() {
    let to = profile("blank");
    let refused = |name: &str, content: Vec<u8>| {
        let file = to.file(name, content);
        matches!(
            rules().try_plan(&to, &file),
            Err(TransferError::BadFile("too many blank lines"))
        )
    };
    let record = "{\"text\":\"a\"}\n";
    let most = format!("{record}{}", "\n \t\r\n".repeat(5_000));
    assert_eq!(
        rules().plan(&to, &to.file("most.jsonl", &most)).history.new,
        1
    );
    assert!(refused("over.jsonl", format!("{most}\n").into_bytes()));
    // Every entry of an archive counts.
    let half = "\n".repeat(5_001);
    let zip = zip_of(&[
        ("manifest.toml", MANIFEST),
        ("permanents.jsonl", &half),
        ("history.jsonl", &half),
    ]);
    assert!(refused("over.zip", zip));
}

#[test]
fn unknown_keys_of_the_manifest_are_named() {
    let to = profile("manifest");
    let manifest = format!(
        "{MANIFEST}app_version='1'\ncreated_ms=1\nhistory=1\npermanents=0\ngroups=[]\n\
         settings=false\nsources=false\nlater='SECRET'\n\"a\\nb\"=1\n{}=1\n[more]\nx='SECRET'\n",
        "k".repeat(500)
    );
    let zip = zip_of(&[
        ("manifest.toml", &manifest),
        ("history.jsonl", "{\"text\":\"a\",\"colour\":1}\n"),
    ]);
    let summary = rules().import(&to, &to.file("in.zip", zip));
    assert_eq!(
        summary.unknown_fields,
        ["a b", "colour", &"k".repeat(40), "later", "more"]
    );
    assert_eq!(summary.history.new, 1);
    assert!(!format!("{summary:?}").contains("SECRET"));
}
