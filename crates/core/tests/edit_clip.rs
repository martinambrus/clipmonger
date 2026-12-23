//! A clip's title and text can be edited: the old content leaves no trace,
//! equal rows never appear, and an edit never creates a clip.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clipmonger_core::hash::{content_hash, legacy_content_hash};
use clipmonger_core::model::{Clip, Rev};
use clipmonger_core::search_matcher::SearchMode;
use clipmonger_core::store::{CompactHit, InsertOutcome, Store, MAX_EDIT_TEXT_BYTES};
use clipmonger_core::EditError;
use rusqlite::Connection;
use uuid::Uuid;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removed when dropped, so repeated runs do not fill the disk. Declared
/// before the store in each test, so that it drops after it.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

fn scratch() -> Scratch {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("cm-edit-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn sql(profile: &Path) -> Connection {
    let conn = Connection::open(profile.join("clipstore.sqlite3")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn
}

type Payloads = Vec<(String, Vec<u8>)>;

fn payloads(items: &[(&str, &[u8])]) -> Payloads {
    items
        .iter()
        .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
        .collect()
}

fn text(body: &str) -> Payloads {
    payloads(&[("text/plain;charset=utf-8", body.as_bytes())])
}

/// A clip as a capture builds it, last used at `time`.
fn clip_of(payloads: &Payloads, time: i64) -> Clip {
    let body = payloads
        .iter()
        .find(|(mime, _)| mime.starts_with("text/plain"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_default();
    Clip {
        id: Uuid::now_v7(),
        created_ms: time,
        source_app: Some("editor".to_string()),
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: body.chars().take(200).collect(),
        search_text: body,
        formats: Vec::new(),
        bytes_total: payloads.iter().map(|(_, b)| b.len() as u64).sum(),
        content_hash: String::new(),
        rev: Rev {
            wall_ms: time,
            dev: "dev-test".to_string(),
            ctr: 0,
        },
        last_used_ms: time,
        origin_dev: "dev-test".to_string(),
        origin: "x11".to_string(),
    }
}

fn add(store: &Store, payloads: &Payloads, time: i64) -> Uuid {
    let clip = clip_of(payloads, time);
    assert_eq!(
        store.insert_clip(&clip, payloads).unwrap(),
        InsertOutcome::Inserted(clip.id)
    );
    clip.id
}

fn get(store: &Store, id: Uuid) -> (Clip, Payloads) {
    store.get_clip(id).unwrap().unwrap()
}

fn live(store: &Store) -> Vec<Uuid> {
    store
        .list_history(10_000, 0, false)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect()
}

fn rows(profile: &Path) -> i64 {
    sql(profile)
        .query_row("SELECT count(*) FROM clips", [], |r| r.get(0))
        .unwrap()
}

/// Which markers occur in the database, its WAL or a blob file.
fn leftovers(profile: &Path, markers: &[&str]) -> Vec<String> {
    let mut files = vec![
        profile.join("clipstore.sqlite3"),
        profile.join("clipstore.sqlite3-wal"),
    ];
    for entry in std::fs::read_dir(profile.join("blobs")).unwrap() {
        files.push(entry.unwrap().path());
    }
    let mut found = Vec::new();
    for file in files {
        let Ok(data) = std::fs::read(&file) else {
            assert!(!file.exists(), "unreadable {}", file.display());
            continue;
        };
        for marker in markers {
            let lower = marker.to_ascii_lowercase();
            if [marker.as_bytes(), lower.as_bytes()]
                .iter()
                .any(|needle| data.windows(needle.len()).any(|w| w == *needle))
            {
                let name = file.file_name().unwrap().to_string_lossy();
                found.push(format!("{marker} in {name}"));
            }
        }
    }
    found
}

#[track_caller]
fn assert_all_present(profile: &Path, markers: &[&str]) {
    let found = leftovers(profile, markers);
    for marker in markers {
        assert!(
            found.iter().any(|f| f.starts_with(marker)),
            "control: the scan must find {marker} before the edit"
        );
    }
}

#[track_caller]
fn assert_none_present(profile: &Path, markers: &[&str]) {
    let found = leftovers(profile, markers);
    assert!(found.is_empty(), "content left behind: {found:?}");
}

/// Larger than the inline limit, with the marker in the middle.
fn blob_sized(marker: &str) -> String {
    format!("{0} {marker} {0}", ".".repeat(150 * 1024))
}

#[test]
fn an_edited_text_leaves_no_old_content_on_disk() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let inline = add(
        &store,
        &payloads(&[
            ("text/plain", b"Qzv9OldTextMk words".as_slice()),
            ("text/html", b"<p>Wkj9OldHtmlMk</p>".as_slice()),
        ]),
        1,
    );
    let large = add(&store, &text(&blob_sized("Hmf9OldBlobMk")), 2);
    let markers = ["Qzv9OldTextMk", "Wkj9OldHtmlMk", "Hmf9OldBlobMk"];
    assert_all_present(&profile, &markers);

    assert_eq!(
        store
            .edit_clip(inline, None, Some("new one"), None)
            .unwrap(),
        None
    );
    assert_eq!(
        store.edit_clip(large, None, Some("new two"), None).unwrap(),
        None
    );

    assert_none_present(&profile, &markers);
    assert_eq!(get(&store, inline).1, text("new one"));
    assert_eq!(get(&store, large).1, text("new two"));
}

#[test]
fn a_replaced_title_leaves_no_trace() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let id = add(&store, &text("body"), 1);
    store
        .edit_clip(id, Some("Ttl9OldNameMk"), None, None)
        .unwrap();
    assert_all_present(&profile, &["Ttl9OldNameMk"]);
    store.edit_clip(id, Some("second"), None, None).unwrap();
    assert_none_present(&profile, &["Ttl9OldNameMk"]);
    assert_eq!(store.clip_title(id).unwrap(), "second");
}

#[test]
fn a_title_edit_keeps_formats_hash_and_search_text() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let id = add(
        &store,
        &payloads(&[
            ("text/plain", b"body".as_slice()),
            ("text/html", b"<b>body</b>".as_slice()),
        ]),
        7,
    );
    let (before, before_payloads) = get(&store, id);
    assert_eq!(store.clip_title(id).unwrap(), "");

    store
        .edit_clip(id, Some("  one\r\ntwo\nthree  "), None, None)
        .unwrap();

    assert_eq!(store.clip_title(id).unwrap(), "one two three");
    let (after, after_payloads) = get(&store, id);
    assert_eq!(after_payloads, before_payloads);
    assert_eq!(after.content_hash, before.content_hash);
    assert_eq!(after.search_text, before.search_text);
    assert_eq!(after.preview, before.preview);
    assert_eq!(after.last_used_ms, 7);
    assert!(after.rev.ctr > before.rev.ctr);

    let longest = "é".repeat(200);
    store.edit_clip(id, Some(&longest), None, None).unwrap();
    assert!(matches!(
        store.edit_clip(id, Some(&"é".repeat(201)), None, None),
        Err(EditError::Refused(_))
    ));
    assert_eq!(store.clip_title(id).unwrap(), longest);
    store.edit_clip(id, Some(" "), None, None).unwrap();
    assert_eq!(store.clip_title(id).unwrap(), "");
}

#[test]
fn a_text_edit_replaces_every_format_and_what_derives_from_them() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let id = add(
        &store,
        &payloads(&[
            ("text/plain", b"before".as_slice()),
            ("text/html", b"<b>before</b>".as_slice()),
        ]),
        5,
    );
    let newer = add(&store, &text("unrelated"), 9);
    store.set_pinned(id, true).unwrap();
    let body = format!("{}tailword", "after ".repeat(60));

    let typed = format!("{body}\0\0");
    store
        .edit_clip(id, Some("name"), Some(&typed), None)
        .unwrap();

    let (clip, stored) = get(&store, id);
    assert_eq!(stored, text(&body));
    assert_eq!(clip.formats, ["text/plain;charset=utf-8"]);
    assert_eq!(clip.content_hash, content_hash(&text(&body)));
    assert_eq!(clip.search_text, body);
    assert_eq!(clip.preview, body.chars().take(200).collect::<String>());
    assert_eq!(clip.bytes_total, body.len() as u64);
    assert!(clip.pinned);
    assert_eq!(clip.last_used_ms, 5);
    assert!(clip.rev.ctr > 0 && clip.rev.wall_ms > 5);
    assert_eq!(live(&store), [newer, id]);
    assert_eq!(store.clip_title(id).unwrap(), "name");
    assert_eq!(store.search("tailword").unwrap()[0].id, id);
    assert_eq!(store.search("before").unwrap(), [] as [Clip; 0]);
    // A later copy of the new text is this clip.
    let copy = clip_of(&text(&body), 20);
    assert_eq!(
        store.insert_clip(&copy, &text(&body)).unwrap(),
        InsertOutcome::MovedToTop(id)
    );
}

#[test]
fn refused_edits_change_nothing() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let plain = add(&store, &text("kept"), 1);
    let files = add(
        &store,
        &payloads(&[
            ("text/plain", b"/tmp/a".as_slice()),
            ("text/uri-list", b"file:///tmp/a".as_slice()),
        ]),
        2,
    );
    let image = add(&store, &payloads(&[("image/png", b"png".as_slice())]), 3);
    let long = "x".repeat(MAX_EDIT_TEXT_BYTES + 1);
    for (id, title, body) in [
        (plain, None, None),
        (plain, None, Some("")),
        (plain, None, Some("\0\0")),
        (plain, Some("t"), Some(long.as_str())),
        (files, Some("t"), Some("new")),
        (image, Some("t"), Some("new")),
    ] {
        let before = get(&store, id);
        assert!(matches!(
            store.edit_clip(id, title, body, None),
            Err(EditError::Refused(_))
        ));
        assert_eq!(get(&store, id), before);
        assert_eq!(store.clip_title(id).unwrap(), "");
    }
    // A title is fine on any clip, and the longest text on a text clip.
    store.edit_clip(files, Some("list"), None, None).unwrap();
    store.edit_clip(image, Some("shot"), None, None).unwrap();
    store
        .edit_clip(plain, None, Some(&long[1..]), None)
        .unwrap();
}

#[test]
fn an_equal_clip_of_any_age_survives_and_the_edited_one_is_erased() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let other = add(&store, &text("target"), 1);
    // Far outside the window that captures deduplicate in.
    for n in 0..105 {
        add(&store, &text(&format!("filler {n}")), 10 + n);
    }
    let edited = add(&store, &text("Mrg9SourceMk"), 500);
    store.set_pinned(edited, true).unwrap();
    store
        .edit_clip(other, Some("Mrg9OtherTitleMk"), None, None)
        .unwrap();
    store.edit_clip(edited, Some("mine"), None, None).unwrap();

    assert_eq!(
        store.edit_clip(edited, None, Some("target"), None).unwrap(),
        Some(other)
    );

    let (clip, _) = get(&store, other);
    assert!(clip.pinned);
    assert_eq!(clip.last_used_ms, 500);
    assert_eq!(store.clip_title(other).unwrap(), "mine");
    let ids = live(&store);
    assert_eq!(ids.len(), 106);
    assert!(!ids.contains(&edited));
    assert!(get(&store, edited).0.removed);
    assert_eq!(store.clip_title(edited).unwrap(), "");
    assert_none_present(&profile, &["Mrg9SourceMk", "Mrg9OtherTitleMk"]);
}

#[test]
fn a_merge_keeps_the_survivors_title_pin_and_recency_when_they_are_better() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let edited = add(&store, &text("source"), 1);
    let other = add(&store, &text("target"), 90);
    store.set_pinned(other, true).unwrap();
    store.edit_clip(other, Some("theirs"), None, None).unwrap();
    let before = rows(&profile);

    assert_eq!(
        store.edit_clip(edited, None, Some("target"), None).unwrap(),
        Some(other)
    );

    let (clip, _) = get(&store, other);
    assert!(clip.pinned);
    assert_eq!(clip.last_used_ms, 90);
    assert_eq!(store.clip_title(other).unwrap(), "theirs");
    assert_eq!(rows(&profile), before);
    assert_eq!(live(&store), [other]);
}

#[test]
fn a_clip_stored_with_a_legacy_hash_is_merged_too() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let old_payloads = payloads(&[("text/plain", b"legacy body".as_slice())]);
    let other = add(&store, &old_payloads, 1);
    // A 16-digit identity, as versions before the canonical hash wrote.
    sql(&profile)
        .execute(
            "UPDATE clips SET content_hash=?1 WHERE id=?2",
            [
                &legacy_content_hash(&old_payloads)[..16],
                &other.to_string(),
            ],
        )
        .unwrap();
    let edited = add(&store, &text("source"), 2);

    assert_eq!(
        store
            .edit_clip(edited, None, Some("legacy body"), None)
            .unwrap(),
        Some(other)
    );
    assert_eq!(live(&store), [other]);
}

#[test]
fn another_content_hash_than_expected_is_a_conflict() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let id = add(&store, &text("first"), 1);
    let seen = get(&store, id).0.content_hash;
    store
        .edit_clip(id, None, Some("second"), Some(&seen))
        .unwrap();
    assert!(matches!(
        store.edit_clip(id, Some("t"), Some("third"), Some(&seen)),
        Err(EditError::Conflict)
    ));
    assert_eq!(get(&store, id).1, text("second"));
    assert_eq!(store.clip_title(id).unwrap(), "");
}

#[test]
fn a_deleted_or_unknown_clip_is_not_recreated() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let id = add(&store, &text("gone"), 1);
    store.soft_delete(id).unwrap();
    let before = rows(&profile);
    for id in [id, Uuid::now_v7()] {
        assert!(matches!(
            store.edit_clip(id, Some("t"), Some("back"), None),
            Err(EditError::NotFound)
        ));
        assert_eq!(store.clip_title(id).unwrap(), "");
    }
    assert_eq!(rows(&profile), before);
    assert_eq!(live(&store), [] as [Uuid; 0]);
}

#[test]
fn a_failure_midway_leaves_the_clip_as_it_was() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let id = add(
        &store,
        &payloads(&[
            ("text/plain", b"intactword".as_slice()),
            ("text/html", b"<b>intactword</b>".as_slice()),
        ]),
        1,
    );
    let other = add(&store, &text("target"), 2);
    let before = get(&store, id);
    sql(&profile)
        .execute_batch(
            "CREATE TRIGGER no_update BEFORE UPDATE ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;",
        )
        .unwrap();

    for body in ["replacement", "target"] {
        assert!(matches!(
            store.edit_clip(id, Some("t"), Some(body), None),
            Err(EditError::Core(_))
        ));
        assert_eq!(get(&store, id), before);
        assert_eq!(store.clip_title(id).unwrap(), "");
        assert_eq!(store.search("intactword").unwrap().len(), 1);
    }
    assert_eq!(live(&store), [other, id]);
}

#[test]
fn a_recovery_handle_refuses_edits_and_reads_a_store_without_titles() {
    let profile = scratch();
    {
        let store = Store::open(&profile).unwrap();
        add(&store, &text("body"), 1);
        search(&store, "", SearchMode::Substring);
    }
    // As an older version leaves it.
    sql(&profile)
        .execute_batch("DROP TABLE clip_extras")
        .unwrap();
    let store = Store::open_readonly_recovery(&profile).unwrap();
    let id = live(&store)[0];
    assert!(matches!(
        store.edit_clip(id, Some("t"), None, None),
        Err(EditError::Core(error)) if error.code() == "unsupported"
    ));
    assert_eq!(store.clip_title(id).unwrap(), "");
    assert_eq!(search(&store, "body", SearchMode::Substring).len(), 1);
}

#[test]
fn opening_erases_the_title_of_a_clip_an_older_version_removed() {
    let profile = scratch();
    let id = {
        let store = Store::open(&profile).unwrap();
        let id = add(&store, &text("body"), 1);
        store
            .edit_clip(id, Some("Ttl9StaleMk"), None, None)
            .unwrap();
        id
    };
    // An older version erases the clip without knowing the title table.
    sql(&profile)
        .execute_batch("UPDATE clips SET removed=1, preview='', search_text=''")
        .unwrap();
    assert_all_present(&profile, &["Ttl9StaleMk"]);

    let store = Store::open(&profile).unwrap();

    assert_eq!(store.clip_title(id).unwrap(), "");
    store.maintain_erasure().unwrap();
    assert_none_present(&profile, &["Ttl9StaleMk"]);
}

fn search(store: &Store, query: &str, mode: SearchMode) -> Vec<CompactHit> {
    if !store.is_read_only() {
        store
            .prepare_compact_history_index(
                Duration::from_secs(10),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
    }
    let token = store.begin_compact_scan_mode(1, query, mode).unwrap();
    let mut hits = Vec::new();
    loop {
        let chunk = store.step_compact_scan(1, token, 7, 1, 1).unwrap();
        hits.extend(chunk.rows);
        if chunk.done {
            return hits;
        }
    }
}

#[test]
fn the_popup_search_matches_titles_in_every_mode() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let titled = add(&store, &text("some body"), 1);
    let plain = add(&store, &text("other text"), 2);
    store
        .edit_clip(titled, Some("Quarterly figures"), None, None)
        .unwrap();

    for (mode, query) in [
        (SearchMode::Substring, "quarterly"),
        (SearchMode::Words, "figures quarterly"),
        // Words may be spread over the title and the text.
        (SearchMode::Words, "body figures"),
        (SearchMode::Fuzzy, "qtrfg"),
        (SearchMode::Regex, "^quart.*ures$"),
    ] {
        let hits = search(&store, query, mode);
        assert_eq!(hits.len(), 1, "{mode:?} {query}");
        assert_eq!(hits[0].id, titled.to_string());
        assert_eq!(hits[0].title.as_deref(), Some("Quarterly figures"));
        assert_eq!(hits[0].preview, "some body");
    }
    // Ranked by where the title matches, as a preview is.
    for (query, tier) in [("quarterly", 0), ("figures", 1), ("gures", 2)] {
        let hits = search(&store, query, SearchMode::Substring);
        assert_eq!(hits[0].match_tier, tier, "{query}");
    }
    let all = search(&store, "", SearchMode::Substring);
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, plain.to_string());
    assert_eq!(all[0].title, None);
}
