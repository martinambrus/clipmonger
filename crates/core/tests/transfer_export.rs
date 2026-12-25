//! Export to ZIP and JSON Lines.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clipmonger_core::model::{Clip, Rev};
use clipmonger_core::store::Store;
use clipmonger_core::transfer::archive::Manifest;
use clipmonger_core::transfer::export::{export, ExportOptions, ExportSummary, Format, Permanents};
use clipmonger_core::transfer::record::{PermanentRecord, Record};
use clipmonger_core::transfer::TransferError;
use uuid::Uuid;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A test folder, removed when the test that made it ends.
struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The store is declared first, so it drops before its folder is removed.
struct Profile {
    store: Store,
    dir: TestDir,
}

fn profile(tag: &str) -> Profile {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("cm-export-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = TestDir(dir);
    let store = Store::open(&dir.0.join("profile")).expect("open store");
    Profile { store, dir }
}

impl Profile {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    fn add(&self, at: i64, payloads: &[(&str, &[u8])]) -> Uuid {
        let id = Uuid::now_v7();
        let payloads: Vec<(String, Vec<u8>)> = payloads
            .iter()
            .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
            .collect();
        let clip = sample_clip(id, at, &payloads);
        if payloads.is_empty() {
            self.store.insert_metadata_capture(&clip).unwrap();
        } else {
            self.store.insert_clip(&clip, &payloads).unwrap();
        }
        id
    }

    fn text(&self, at: i64, text: &str) -> Uuid {
        self.add(at, &[(UTF8, text.as_bytes())])
    }

    fn export(&self, target: &Path, options: &ExportOptions) -> ExportSummary {
        export(&self.store, target, options, &mut |_, _| true).unwrap()
    }
}

const UTF8: &str = "text/plain;charset=utf-8";

fn sample_clip(id: Uuid, at: i64, payloads: &[(String, Vec<u8>)]) -> Clip {
    Clip {
        id,
        created_ms: at - 1,
        source_app: Some("secret-app".to_string()),
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: "preview".to_string(),
        search_text: "search".to_string(),
        formats: payloads.iter().map(|p| p.0.clone()).collect(),
        bytes_total: payloads.iter().map(|p| p.1.len() as u64).sum(),
        content_hash: format!("hash-{}", id.as_simple()),
        rev: Rev {
            wall_ms: at,
            dev: "secret-device".to_string(),
            ctr: 0,
        },
        last_used_ms: at,
        origin_dev: "secret-device".to_string(),
        origin: "test".to_string(),
    }
}

fn zip_entries(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut entry = zip.by_index(i).unwrap();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (entry.name().unwrap().into_owned(), bytes)
        })
        .collect()
}

fn entry(entries: &[(String, Vec<u8>)], name: &str) -> String {
    let (_, bytes) = entries.iter().find(|e| e.0 == name).expect(name);
    String::from_utf8(bytes.clone()).unwrap()
}

fn entry_names(entries: &[(String, Vec<u8>)]) -> BTreeSet<&str> {
    entries.iter().map(|e| e.0.as_str()).collect()
}

fn records(lines: &str) -> Vec<Record> {
    lines
        .lines()
        .map(|line| Record::decode(line.as_bytes()).unwrap().record)
        .collect()
}

fn history_texts(lines: &str) -> Vec<String> {
    records(lines)
        .into_iter()
        .filter_map(|record| match record {
            Record::History(h) => Some(String::from_utf8(h.payloads[0].1.clone()).unwrap()),
            _ => None,
        })
        .collect()
}

fn everything() -> ExportOptions {
    ExportOptions {
        history: true,
        permanents: Permanents::All,
        ..ExportOptions::default()
    }
}

#[test]
fn zip_holds_history_permanents_and_a_manifest() {
    let p = profile("zip");
    // Over the inline limit, so it is a blob file.
    let png: Vec<u8> = (0..300_000_u32).map(|i| (i % 251) as u8).collect();
    let rich = p.add(
        2_000,
        &[
            (UTF8, b"rich"),
            ("text/html", b"<b>rich</b>"),
            ("image/png", &png),
            ("x-os/win:HTML Format", b"native"),
        ],
    );
    p.store.set_pinned(rich, true).unwrap();
    p.store
        .edit_clip(rich, Some("My title"), None, None)
        .unwrap();
    p.text(1_000, "older");
    p.store
        .create_permanent("work", "sig", Some("ctrl+alt+1"), "Regards")
        .unwrap();
    p.store.create_perm_group("empty").unwrap();

    let target = p.path("out.zip");
    let summary = p.export(&target, &everything());
    assert_eq!((summary.history, summary.permanents), (2, 1));
    assert_eq!(summary.groups, ["empty", "work"]);
    assert!(!summary.settings);

    let entries = zip_entries(&target);
    assert_eq!(
        entry_names(&entries),
        ["manifest.toml", "history.jsonl", "permanents.jsonl"].into()
    );
    let manifest: Manifest = toml::from_str(&entry(&entries, "manifest.toml")).unwrap();
    assert_eq!(manifest.format, "clipmonger-export");
    assert_eq!(manifest.format_version, 1);
    assert_eq!(manifest.app_version, env!("CARGO_PKG_VERSION"));
    assert!(manifest.created_ms > 1_600_000_000_000);
    assert_eq!((manifest.history, manifest.permanents), (2, 1));
    assert_eq!(manifest.groups, ["empty", "work"]);
    assert!(!manifest.settings && !manifest.sources);

    let history = records(&entry(&entries, "history.jsonl"));
    let Record::History(first) = &history[0] else {
        panic!("not history");
    };
    assert!(first.pinned);
    assert_eq!(first.title, "My title");
    assert_eq!(first.created_ms, Some(1_999));
    assert_eq!(first.used_ms, Some(2_000));
    let mut payloads = first.payloads.clone();
    payloads.sort();
    assert_eq!(
        payloads,
        [
            ("image/png".to_string(), png),
            ("text/html".to_string(), b"<b>rich</b>".to_vec()),
            (UTF8.to_string(), b"rich".to_vec()),
        ]
    );
    assert_eq!(history_texts(&entry(&entries, "history.jsonl")).len(), 2);

    assert_eq!(
        records(&entry(&entries, "permanents.jsonl")),
        [
            Record::Group("empty".into()),
            Record::Group("work".into()),
            Record::Permanent(PermanentRecord {
                is_macro: false,
                js: None,
                group: "work".into(),
                name: "sig".into(),
                hotkey: Some("ctrl+alt+1".into()),
                text: "Regards".into(),
            }),
        ]
    );

    let allowed: BTreeSet<&str> = [
        "v",
        "type",
        "created_ms",
        "used_ms",
        "pinned",
        "title",
        "text",
        "text_mime",
        "formats",
        "group",
        "name",
        "hotkey",
    ]
    .into();
    for name in ["history.jsonl", "permanents.jsonl"] {
        let lines = entry(&entries, name);
        assert!(!lines.contains("secret-"), "{name}");
        assert!(!lines.contains("hash-"), "{name}");
        assert!(!lines.contains(&rich.to_string()), "{name}");
        for line in lines.lines() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            for key in value.as_object().unwrap().keys() {
                assert!(allowed.contains(key.as_str()), "{key}");
            }
        }
    }
}

#[test]
fn removed_clips_and_stubs_stay_behind() {
    let p = profile("removed");
    p.text(3, "kept");
    let gone = p.text(2, "deleted-text");
    p.store.soft_delete(gone).unwrap();
    // Before the stub: with no canonical content it would count as the stub.
    p.add(4, &[("x-os/win:HTML Format", b"native")]);
    p.add(1, &[]);

    let target = p.path("out.jsonl");
    let options = ExportOptions {
        format: Format::Jsonl,
        ..everything()
    };
    let summary = p.export(&target, &options);
    let lines = std::fs::read_to_string(&target).unwrap();
    assert_eq!(history_texts(&lines), ["kept"]);
    assert_eq!(summary.history, 1);
    assert_eq!(summary.skipped.without_content, 2);
    assert_eq!(summary.skipped.deleted, 0);
}

#[test]
fn sources_only_when_asked() {
    let p = profile("sources");
    p.text(1, "a");
    for sources in [false, true] {
        let target = p.path(&format!("{sources}.zip"));
        p.export(
            &target,
            &ExportOptions {
                history: true,
                sources,
                ..ExportOptions::default()
            },
        );
        let entries = zip_entries(&target);
        assert_eq!(
            entry_names(&entries),
            ["manifest.toml", "history.jsonl"].into()
        );
        let manifest: Manifest = toml::from_str(&entry(&entries, "manifest.toml")).unwrap();
        assert_eq!(manifest.sources, sources);
        let lines = entry(&entries, "history.jsonl");
        assert_eq!(lines.contains("secret-app"), sources);
        assert_eq!(lines.contains("source_os"), sources);
    }
}

#[test]
fn chosen_groups_and_other_kinds() {
    let p = profile("groups");
    p.store.create_permanent("a", "one", None, "1").unwrap();
    p.store.create_permanent("b", "two", None, "2").unwrap();
    p.store.create_perm_group("empty").unwrap();
    let macro_clip = p.store.create_permanent("a", "mac", None, "m").unwrap();
    let db = rusqlite::Connection::open(p.path("profile").join("clipstore.sqlite3")).unwrap();
    db.execute(
        "UPDATE permanents SET kind='System' WHERE id=?1",
        [macro_clip.id.to_string()],
    )
    .unwrap();
    drop(db);

    let target = p.path("out.zip");
    let options = ExportOptions {
        permanents: Permanents::Groups(vec!["empty".into(), "a".into(), "a".into()]),
        ..ExportOptions::default()
    };
    let summary = p.export(&target, &options);
    assert_eq!(summary.groups, ["a", "empty"]);
    assert_eq!((summary.history, summary.permanents), (0, 1));
    assert_eq!(summary.skipped.not_paste, 1);
    let entries = zip_entries(&target);
    assert_eq!(
        entry_names(&entries),
        ["manifest.toml", "permanents.jsonl"].into()
    );
    let lines = entry(&entries, "permanents.jsonl");
    assert_eq!(records(&lines).len(), 3);
    assert!(!lines.contains("two"));

    let unknown = ExportOptions {
        permanents: Permanents::Groups(vec!["a".into(), "nope".into()]),
        ..ExportOptions::default()
    };
    let target = p.path("unknown.zip");
    let result = export(&p.store, &target, &unknown, &mut |_, _| true);
    assert!(matches!(result, Err(TransferError::UnknownGroup(name)) if name == "nope"));
    assert!(!target.exists());
}

#[test]
fn settings_only_when_given_and_only_in_a_zip() {
    let p = profile("settings");
    let target = p.path("out.zip");
    let options = ExportOptions {
        settings: Some("[history]\nmax_items = 5\n".to_string()),
        ..ExportOptions::default()
    };
    let summary = p.export(&target, &options);
    assert!(summary.settings);
    let entries = zip_entries(&target);
    assert_eq!(
        entry_names(&entries),
        ["manifest.toml", "settings.toml"].into()
    );
    assert_eq!(
        entry(&entries, "settings.toml"),
        "[history]\nmax_items = 5\n"
    );
    let manifest: Manifest = toml::from_str(&entry(&entries, "manifest.toml")).unwrap();
    assert!(manifest.settings);

    let jsonl = ExportOptions {
        format: Format::Jsonl,
        ..options
    };
    let target = p.path("out.jsonl");
    let result = export(&p.store, &target, &jsonl, &mut |_, _| true);
    assert!(matches!(result, Err(TransferError::SettingsNeedZip)));
    assert!(!target.exists());
}

#[test]
fn a_missing_blob_file_skips_that_clip_only() {
    let p = profile("blob");
    p.text(2, "small");
    p.add(1, &[("image/png", &vec![7; 300_000])]);
    let blobs = p.path("profile").join("blobs");
    let mut removed = 0;
    for file in std::fs::read_dir(&blobs).unwrap() {
        let file = file.unwrap();
        if file.file_type().unwrap().is_file() && file.metadata().unwrap().len() == 300_000 {
            std::fs::remove_file(file.path()).unwrap();
            removed += 1;
        }
    }
    assert_eq!(removed, 1);
    let target = p.path("out.zip");
    let summary = p.export(&target, &everything());
    assert_eq!(summary.history, 1);
    assert_eq!(summary.skipped.unreadable, 1);
}

#[test]
fn a_clip_deleted_while_exporting_is_counted() {
    let p = profile("meanwhile");
    p.text(2, "first");
    let second = p.text(1, "second");
    let target = p.path("out.zip");
    let summary = export(&p.store, &target, &everything(), &mut |done, _| {
        if done == 1 {
            p.store.soft_delete(second).unwrap();
        }
        true
    })
    .unwrap();
    assert_eq!(summary.history, 1);
    assert_eq!(summary.skipped.deleted, 1);
}

#[test]
fn records_over_a_cap_are_skipped_and_counted() {
    let p = profile("caps");
    // Only an older version saved one this long.
    p.store.create_permanent("g", "big", None, "x").unwrap();
    rusqlite::Connection::open(p.path("profile").join("clipstore.sqlite3"))
        .unwrap()
        .execute(
            "UPDATE permanents SET body=?1 WHERE name='big'",
            [&"x".repeat(600 * 1024)],
        )
        .unwrap();
    p.store.create_permanent("g", "ok", None, "x").unwrap();
    let mime = format!("application/{}", "x".repeat(200));
    p.add(1, &[(&mime, b"1")]);
    let target = p.path("out.zip");
    let summary = p.export(&target, &everything());
    assert_eq!((summary.history, summary.permanents), (0, 1));
    assert_eq!(summary.skipped.over_limit, 2);
}

#[test]
fn progress_counts_clips_and_cancel_leaves_the_old_file() {
    let p = profile("cancel");
    p.text(2, "a");
    p.text(1, "b");
    p.store.create_permanent("g", "n", None, "x").unwrap();
    let target = p.path("out.zip");
    let mut seen = Vec::new();
    export(&p.store, &target, &everything(), &mut |done, total| {
        seen.push((done, total));
        true
    })
    .unwrap();
    assert_eq!(seen, [(0, 3), (1, 3), (2, 3), (3, 3)]);

    let before = std::fs::read(&target).unwrap();
    for stop_at in 0..=3 {
        for overwrite in [false, true] {
            let fresh = p.path("fresh.zip");
            let path = if overwrite { &target } else { &fresh };
            let options = ExportOptions {
                overwrite,
                ..everything()
            };
            let result = export(&p.store, path, &options, &mut |done, _| done < stop_at);
            assert!(matches!(result, Err(TransferError::Cancelled)));
            assert!(!fresh.exists());
        }
    }
    assert_eq!(std::fs::read(&target).unwrap(), before);
    assert!(matches!(
        export(&p.store, &target, &everything(), &mut |_, _| true),
        Err(TransferError::TargetExists)
    ));
    assert_eq!(std::fs::read(&target).unwrap(), before);
    let names: BTreeSet<String> = std::fs::read_dir(&p.dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["out.zip".to_string(), "profile".to_string()].into());

    let options = ExportOptions {
        overwrite: true,
        history: true,
        ..ExportOptions::default()
    };
    p.export(&target, &options);
    assert_eq!(zip_entries(&target).len(), 2);
}

#[cfg(unix)]
#[test]
fn the_export_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let p = profile("mode");
    let target = p.path("out.zip");
    p.export(&target, &everything());
    let mode = std::fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// A row that cannot be read, of a group not asked for, shows that its
/// content was never loaded.
#[test]
fn the_export_of_one_group_reads_no_other_one() {
    let p = profile("one-group");
    p.store.create_permanent("a", "one", None, "1").unwrap();
    p.store.create_permanent("b", "two", None, "2").unwrap();
    rusqlite::Connection::open(p.path("profile").join("clipstore.sqlite3"))
        .unwrap()
        .execute_batch("UPDATE permanents SET kind = 'unreadable' WHERE grp = 'b';")
        .unwrap();
    let options = ExportOptions {
        permanents: Permanents::Groups(vec!["a".into()]),
        ..ExportOptions::default()
    };
    let summary = p.export(&p.path("a.zip"), &options);
    assert_eq!((summary.permanents, summary.groups), (1, vec!["a".into()]));
}

/// Export the groups `chosen`, moving the one permanent clip of "shared" to
/// `to` after the clips were chosen and before its text is read.
fn export_while_moving(p: &Profile, chosen: Permanents, to: &str) -> (ExportSummary, PathBuf) {
    let mut moved = p
        .store
        .create_permanent("shared", "n", None, "body")
        .unwrap();
    moved.group = to.to_string();
    let target = p.path("moved.zip");
    let options = ExportOptions {
        permanents: chosen,
        ..ExportOptions::default()
    };
    let summary = export(&p.store, &target, &options, &mut |_, _| {
        assert!(p.store.update_permanent(&moved).unwrap());
        true
    })
    .unwrap();
    (summary, target)
}

#[test]
fn a_clip_moved_out_of_the_chosen_groups_during_the_export_stays_behind() {
    let p = profile("moved-out");
    let chosen = Permanents::Groups(vec!["shared".into()]);
    let (summary, target) = export_while_moving(&p, chosen, "private");
    assert_eq!((summary.permanents, summary.skipped.changed), (0, 1));
    assert_eq!(summary.groups, ["shared"]);
    let written = entry(&zip_entries(&target), "permanents.jsonl");
    assert_eq!(records(&written), [Record::Group("shared".into())]);
}

#[test]
fn a_clip_moved_to_a_new_group_during_a_whole_export_takes_the_group_along() {
    let p = profile("moved-new");
    let (summary, target) = export_while_moving(&p, Permanents::All, "later");
    assert_eq!((summary.permanents, summary.skipped.changed), (1, 0));
    assert!(summary.groups.contains(&"later".to_string()), "{summary:?}");
    let entries = zip_entries(&target);
    let written = records(&entry(&entries, "permanents.jsonl"));
    assert!(
        written.contains(&Record::Group("later".into())),
        "{written:?}"
    );
    let manifest: Manifest = toml::from_str(&entry(&entries, "manifest.toml")).unwrap();
    assert_eq!(manifest.groups, summary.groups);
}
