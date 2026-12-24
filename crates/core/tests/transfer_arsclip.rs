//! Importing from `ArsClip`, on made-up databases.

mod transfer_rig;

#[path = "data/arsclip_sample.rs"]
mod arsclip_sample;

use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};

use arsclip_sample::{add, cf_html, create, sample, u16z, Row, PC, RTF};
use clipmonger_core::transfer::import::{Refusal, Summary};
use clipmonger_core::transfer::record::Cap;
use clipmonger_core::transfer::source::{FileSource, ImportSource as _, Item};
use clipmonger_core::transfer::TransferError;
use rusqlite::Connection;
use transfer_rig::{profile, rules, Profile, UTF8};
use zip::write::{SimpleFileOptions, ZipWriter};

fn sample_file(to: &Profile, name: &str) -> PathBuf {
    let file = to.path(name);
    sample(&file);
    file
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// The format, content and plain text of a row.
type Sample<'a> = (i64, Option<&'a [u8]>, Option<&'a str>);

/// A history row of format 13.
fn text_row<'a>(blob: &'a [u8], index: i64, when: &'a str) -> Row<'a> {
    Row {
        state: 1,
        place: PC,
        format: 13,
        blob: Some(blob),
        index,
        when,
        ..Row::default()
    }
}

/// The payloads of every clip, newest first.
fn stored(of: &Profile) -> Vec<Vec<(String, Vec<u8>)>> {
    of.clips()
        .iter()
        .map(|clip| {
            of.db()
                .prepare("SELECT mime, data FROM clip_payloads WHERE clip_id=?1 ORDER BY mime")
                .unwrap()
                .query_map([clip.id.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .collect()
}

fn text(value: &str) -> (String, Vec<u8>) {
    (UTF8.to_string(), value.as_bytes().to_vec())
}

fn permanents(of: &Profile) -> Vec<(String, String, String)> {
    let mut all: Vec<_> = of
        .store
        .list_permanents(None)
        .unwrap()
        .into_iter()
        .map(|p| (p.group, p.name, p.body))
        .collect();
    all.sort();
    all
}

fn groups(of: &Profile) -> Vec<String> {
    let listed = of.store.list_perm_groups().unwrap();
    listed
        .into_iter()
        .filter(|g| !g.system)
        .map(|g| g.name)
        .collect()
}

/// What `SQLite` makes of a local time.
fn local_ms(when: &str) -> i64 {
    let seconds: i64 = Connection::open_in_memory()
        .unwrap()
        .query_row(
            "SELECT CAST(strftime('%s', ?1, 'utc') AS INTEGER)",
            [when],
            |r| r.get(0),
        )
        .unwrap();
    seconds * 1000
}

const SAMPLE_MESSAGES: [&str; 3] = [
    "removed in ArsClip and not imported: 1",
    "not text, RTF or HTML and skipped: 1",
    "permanent clips with [tags], imported unchanged and pasted as plain text until macros exist: 1",
];

fn check_sample(to: &Profile, done: &Summary) {
    assert_eq!((done.history.new, done.permanents.new), (5, 2), "{done:?}");
    assert_eq!(done.messages, SAMPLE_MESSAGES);
    assert!(done.history.refused.is_empty() && done.permanents.refused.is_empty());
    assert!(done.lines_refused.is_empty());
    let expected = [
        vec![text("first sample")],
        vec![
            ("text/html".to_string(), "<b>bold</b> žltý kôň".into()),
            text("bold žltý kôň"),
        ],
        vec![text("sample bold"), ("text/rtf".to_string(), RTF.to_vec())]
            .into_iter()
            .rev()
            .collect(),
        vec![text("old plain text")],
        vec![text("pinned sample\r\nsecond line")],
    ];
    let mut found = stored(to);
    let mut expected: Vec<_> = expected.into_iter().collect();
    for payloads in found.iter_mut().chain(&mut expected) {
        payloads.sort();
    }
    // The pinned clip is older than the whole list.
    assert_eq!(found, expected);
    let clips = to.clips();
    assert_eq!(
        clips.iter().map(|c| c.pinned).collect::<Vec<_>>(),
        [false, false, false, false, true]
    );
    assert!(clips.iter().all(|c| c.source_os == "windows"));
    assert_eq!(
        permanents(to),
        [
            (
                "Sample group".into(),
                "Signature".into(),
                "Kind regards,\r\nA. Sample".into()
            ),
            (
                "Unlisted group".into(),
                "A macro".into(),
                "[SAMPLETAG]text".into()
            ),
        ]
    );
    assert_eq!(
        groups(to),
        ["Empty group", "Sample group", "Unlisted group"]
    );
    assert!(!format!("{done:?} {:?}", to.snapshot()).contains("REMOVED sample"));
}

#[test]
fn the_database_the_folder_and_a_zip_of_it_import_alike() {
    let from = profile("ars-from");
    let folder = from.path("ArsClip");
    std::fs::create_dir_all(folder.join("clipdatabase")).unwrap();
    std::fs::write(folder.join("arsclip.ini"), "[ArsClip]").unwrap();
    let database = folder.join("clipdatabase").join("clipsSAMPLEPC.dat");
    sample(&database);
    let bytes = std::fs::read(&database).unwrap();
    // Told by content: the name of the file says nothing.
    let renamed = from.file("anything.bin", &bytes);
    let zipped = from.file(
        "backup.zip",
        zip_of(&[
            ("ArsClip/arsclip.ini", b"[ArsClip]"),
            ("ArsClip/clipdatabase/shared.ini", b""),
            ("ArsClip/clipdatabase/clipsSAMPLEPC.dat", &bytes),
        ]),
    );
    let bare_zip = from.file("bare.zip", zip_of(&[("x.bin", &bytes)]));
    for (tag, file) in [
        ("dat", &database),
        ("renamed", &renamed),
        ("folder", &folder),
        ("data-folder", &folder.join("clipdatabase")),
        ("zip", &zipped),
        ("bare-zip", &bare_zip),
    ] {
        let to = profile(tag);
        let done = rules().import(&to, file);
        check_sample(&to, &done);
    }
    assert_eq!(std::fs::read(&database).unwrap(), bytes, "never written to");
    assert_eq!(
        std::fs::read_dir(folder.join("clipdatabase"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn a_second_import_adds_nothing() {
    let to = profile("ars-again");
    let file = sample_file(&to, "clips.dat");
    rules().import(&to, &file);
    let before = to.snapshot();
    let again = rules().import(&to, &file);
    assert_eq!(
        (again.history.new, again.permanents.new),
        (0, 0),
        "{again:?}"
    );
    assert_eq!(
        (again.history.duplicate, again.permanents.duplicate),
        (5, 2)
    );
    assert_eq!(again.new_groups.count, 0);
    assert_eq!(to.snapshot(), before);
}

#[test]
fn history_keeps_the_order_of_the_list_whatever_the_times_say() {
    let to = profile("ars-order");
    let file = to.path("clips.dat");
    let db = create(&file);
    let texts: Vec<Vec<u8>> = ["a", "b", "c", "d", "e"].map(u16z).into();
    // Inserted out of order; "b" and "c" are older than the clip below them,
    // two share a time and one is ahead of the clock.
    for (at, index, when) in [
        (3, 3, "2026-01-05 10:00:00"),
        (0, 0, "2099-01-01 00:00:00"),
        (4, 4, "2026-01-05 10:00:00"),
        (1, 1, "2020-01-01 00:00:00"),
        (2, 2, "not a time"),
    ] {
        add(&db, text_row(&texts[at], index, when));
    }
    drop(db);
    rules().import(&to, &file);
    assert_eq!(to.texts(), ["a", "b", "c", "d", "e"]);
    let clips = to.clips();
    let used: Vec<i64> = clips.iter().map(|c| c.last_used_ms).collect();
    assert!(used.windows(2).all(|pair| pair[0] > pair[1]), "{used:?}");
    assert_eq!(used[4], local_ms("2026-01-05 10:00:00"), "local time");
    assert_eq!(used[3], used[4] + 1);
    assert_eq!(clips[3].created_ms, used[4]);
    assert_eq!(clips[1].created_ms, local_ms("2020-01-01 00:00:00"));
}

#[test]
fn content_decides_what_a_registered_format_is() {
    let to = profile("ars-formats");
    let file = to.path("clips.dat");
    let db = create(&file);
    let html = cf_html("<i>x</i>");
    let mut terminated = html.clone();
    terminated.push(0);
    let odd = u16z("é\u{1}");
    let rows: [Sample<'_>; 6] = [
        (49_000, Some(RTF), Some("rtf twin")),
        (49_001, Some(&terminated), Some("html twin")),
        (49_002, Some(b"<b>no header</b>"), Some("unknown")),
        (13, Some(&odd), None),
        (1, None, None),
        (49_003, None, Some("no content")),
    ];
    for (index, (format, blob, plain)) in (0..).zip(rows) {
        add(
            &db,
            Row {
                format,
                blob,
                plain,
                ..text_row(b"", index, "2026-01-01 00:00:00")
            },
        );
    }
    // Permanent clips keep the plain text only.
    add(
        &db,
        Row {
            state: 4,
            place: "G",
            format: 49_001,
            blob: Some(&html),
            plain: Some("\n  first line \nsecond"),
            ..Row::default()
        },
    );
    add(
        &db,
        Row {
            state: 4,
            place: "G",
            format: 1,
            plain: Some("long name"),
            caption: &"n".repeat(300),
            index: 1,
            ..Row::default()
        },
    );
    add(
        &db,
        Row {
            state: 9,
            ..text_row(&odd, 9, "")
        },
    );
    drop(db);
    let done = rules().import(&to, &file);
    assert_eq!((done.history.new, done.permanents.new), (3, 2), "{done:?}");
    // The row with neither content nor text holds nothing to store.
    assert_eq!(done.history.refused[&Refusal::NotAllowed], 1);
    // The last row is of no kind ArsClip is known to write.
    assert_eq!(done.messages, ["not text, RTF or HTML and skipped: 2"]);
    assert_eq!(done.unknown_types, 1);
    let mut found = stored(&to);
    assert_eq!(found.remove(2), [text("é\u{1}")]);
    assert_eq!(
        found,
        [
            vec![text("rtf twin"), ("text/rtf".to_string(), RTF.to_vec())]
                .into_iter()
                .rev()
                .collect::<Vec<_>>(),
            vec![
                ("text/html".to_string(), b"<i>x</i>".to_vec()),
                text("html twin")
            ]
            .into_iter()
            .collect(),
        ]
        .into_iter()
        .map(|mut p| {
            p.sort();
            p
        })
        .collect::<Vec<_>>()
    );
    assert_eq!(
        permanents(&to),
        [
            (
                "G".into(),
                "first line".into(),
                "\n  first line \nsecond".into()
            ),
            ("G".into(), "n".repeat(200), "long name".into()),
        ]
    );
}

#[test]
fn another_version_and_hotkeys_are_said() {
    let to = profile("ars-version");
    let file = sample_file(&to, "clips.dat");
    Connection::open(&file)
        .unwrap()
        .execute_batch(
            "UPDATE INFO SET INFO_VERSION=7; INSERT INTO HOTKEY2(HOTKEY_KEY) VALUES('x');",
        )
        .unwrap();
    let done = rules().import(&to, &file);
    assert_eq!(done.history.new, 5);
    assert_eq!(
        done.messages.first().unwrap(),
        "this ArsClip database is of an untested version"
    );
    assert_eq!(
        done.messages.last().unwrap(),
        "ArsClip hotkeys are not imported"
    );
    assert_eq!(done.messages.len(), 5);
}

#[test]
fn the_history_limit_takes_the_top_of_the_list_and_pinned_clips() {
    let to = profile("ars-limit");
    let file = sample_file(&to, "clips.dat");
    let mut rules = rules();
    rules.limits.max_items = 2;
    let done = rules.import(&to, &file);
    assert_eq!(done.history.new, 3, "{done:?}");
    assert_eq!(done.history.refused[&Refusal::HistoryLimit], 2);
    assert_eq!(
        to.texts(),
        [
            "first sample",
            "bold žltý kôň",
            "pinned sample\r\nsecond line"
        ]
    );
}

fn several(error: &TransferError) -> bool {
    matches!(error, TransferError::SeveralDatabases(names)
        if names.contains("clipsA.dat") && names.contains("clipsB.dat"))
}

#[test]
fn several_databases_are_named() {
    let to = profile("ars-several");
    let data = to.path("ArsClip").join("clipdatabase");
    std::fs::create_dir_all(&data).unwrap();
    sample(&data.join("clipsA.dat"));
    sample(&data.join("clipsB.dat"));
    let bytes = std::fs::read(data.join("clipsA.dat")).unwrap();
    let zipped = to.file(
        "two.zip",
        zip_of(&[("d/clipsA.dat", &bytes), ("d/clipsB.dat", &bytes)]),
    );
    for file in [&to.path("ArsClip"), &zipped] {
        let error = rules().try_plan(&to, file).unwrap_err();
        assert!(several(&error), "{error:?}");
    }
    // Another database beside the one of the usual name is not in the way.
    std::fs::rename(data.join("clipsB.dat"), data.join("other.db")).unwrap();
    let beside = to.file(
        "beside.zip",
        zip_of(&[("d/other.db", &bytes), ("d/clipsA.dat", &bytes)]),
    );
    for file in [&to.path("ArsClip"), &beside] {
        assert_eq!(rules().plan(&to, file).history.new, 5);
    }
}

/// The sample after `change`.
fn changed(to: &Profile, name: &str, change: &str) -> PathBuf {
    let file = sample_file(to, name);
    Connection::open(&file)
        .unwrap()
        .execute_batch(change)
        .unwrap();
    file
}

#[test]
fn hostile_databases_are_refused_whole() {
    let to = profile("ars-hostile");
    let before = to.snapshot();
    let bad = |file: &Path| {
        let error = rules().try_plan(&to, file).unwrap_err();
        assert!(
            matches!(error, TransferError::BadFile(_)),
            "{}: {error:?}",
            file.display()
        );
    };
    let not = |file: &Path| {
        let error = rules().try_plan(&to, file).unwrap_err();
        assert!(
            matches!(error, TransferError::NotAnExport),
            "{}: {error:?}",
            file.display()
        );
    };
    // The header and nothing a database has.
    let mut junk = b"SQLite format 3\0".to_vec();
    junk.extend([0xa5; 4096]);
    bad(&to.file("junk", &junk));
    let other = to.path("other.db");
    Connection::open(&other)
        .unwrap()
        .execute_batch("CREATE TABLE t(a)")
        .unwrap();
    not(&other);
    let empty = to.path("empty-folder");
    std::fs::create_dir_all(&empty).unwrap();
    not(&empty);
    for (name, change) in [
        (
            "view",
            "ALTER TABLE CLIPS RENAME TO real; CREATE VIEW CLIPS AS SELECT * FROM real",
        ),
        (
            "virtual",
            "DROP TABLE PERMGROUPS; CREATE VIRTUAL TABLE PERMGROUPS USING fts5(PERMGROUPS_INDEX, PERMGROUPS_LOCATION)",
        ),
        ("one-table", "DROP TABLE PERMGROUPS"),
        ("column", "ALTER TABLE CLIPS DROP COLUMN CLIP_INDEX"),
        (
            "rowid",
            "ALTER TABLE CLIPS RENAME TO old; CREATE TABLE CLIPS AS SELECT *, 1 AS _rowid_ FROM old",
        ),
        (
            "computed",
            "ALTER TABLE CLIPS DROP COLUMN CLIP_CLIP; \
             ALTER TABLE CLIPS ADD COLUMN CLIP_CLIP BLOB AS (zeroblob(100000000))",
        ),
    ] {
        bad(&changed(&to, name, change));
    }
    let traversal = to.file(
        "traversal.zip",
        zip_of(&[("../clips.dat", &std::fs::read(&other).unwrap())]),
    );
    let error = rules().try_plan(&to, &traversal).unwrap_err();
    assert!(matches!(error, TransferError::Core(_)), "{error:?}");
    assert!(!to.dir.0.parent().unwrap().join("clips.dat").exists());
    assert_eq!(to.snapshot(), before);
}

#[test]
fn oversized_content_is_refused_without_being_read() {
    let to = profile("ars-huge");
    // Over the caps: 128 MiB for history, 1 MiB for a permanent clip.
    let file = changed(
        &to,
        "clips.dat",
        "UPDATE CLIPS SET CLIP_CLIP=zeroblob(134217729) WHERE CLIP_PINNED=2; \
         UPDATE CLIPS SET CLIP_CLIP=zeroblob(2000000) WHERE CLIP_LOCATION='Sample group'; \
         UPDATE CLIPS SET CLIP_LOCATION=printf('%.*c', 5000, 'g') \
         WHERE CLIP_LOCATION='Unlisted group';",
    );
    let done = rules().import(&to, &file);
    assert_eq!((done.history.new, done.permanents.new), (4, 0), "{done:?}");
    assert_eq!(
        done.lines_refused,
        [
            (Refusal::OverCap(Cap::Line), 1),
            (Refusal::OverCap(Cap::Name), 1),
            (Refusal::OverCap(Cap::Permanent), 1),
        ]
        .into()
    );
}

#[test]
fn a_database_that_changes_after_the_plan_is_refused() {
    let to = profile("ars-changed");
    let file = sample_file(&to, "clips.dat");
    let planned = rules().plan(&to, &file);
    Connection::open(&file)
        .unwrap()
        .execute_batch("UPDATE CLIPS SET CLIP_INDEX=9 WHERE CLIP_INDEX=0 AND CLIP_PINNED=1")
        .unwrap();
    let source = clipmonger_core::transfer::source::FileSource::new(&file);
    let error = rules().with(|policy| {
        clipmonger_core::transfer::import::apply(
            &to.store,
            &source,
            &planned.digest,
            policy,
            &mut |_, _| true,
        )
    });
    assert!(matches!(error, Err(TransferError::Changed)), "{error:?}");
    assert_eq!(to.texts().len(), 0);
}

#[test]
fn rows_left_in_a_wal_file_are_said() {
    let from = profile("ars-wal");
    let folder = from.path("ArsClip");
    std::fs::create_dir_all(&folder).unwrap();
    let database = folder.join("clipsSAMPLEPC.dat");
    sample(&database);
    let bytes = std::fs::read(&database).unwrap();
    let said = |file: &Path| {
        let done = rules().plan(&profile("ars-wal-to"), file);
        done.messages
            .iter()
            .any(|m| m.contains("-wal") && m.contains("close ArsClip and check again"))
    };
    let zipped = |name: &str, wal: &[u8]| {
        from.file(
            name,
            zip_of(&[
                ("ArsClip/clipsSAMPLEPC.dat", &bytes),
                ("ArsClip/clipsSAMPLEPC.dat-wal", wal),
            ]),
        )
    };
    assert!(!said(&database));
    let wal = folder.join("clipsSAMPLEPC.dat-wal");
    std::fs::write(&wal, b"").unwrap();
    assert!(!said(&database), "an empty one holds no rows");
    assert!(!said(&zipped("empty.zip", b"")));
    std::fs::write(&wal, b"rows").unwrap();
    assert!(said(&database));
    assert!(said(&folder));
    assert!(said(&zipped("open.zip", b"rows")));
}

/// A database may be a gigabyte: the copy and the look through its rows are
/// both places to cancel, before the first clip comes out.
#[test]
fn a_large_database_can_be_cancelled_while_it_is_copied_and_looked_through() {
    let to = profile("ars-cancel");
    let file = to.path("clips.dat");
    arsclip_sample::sample(&file);
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch(
            "CREATE TABLE PAD(b BLOB); INSERT INTO PAD VALUES(zeroblob(12582912));
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10000)
             INSERT INTO CLIPS(CLIP_PINNED, CLIP_LOCATION, CLIP_FORMAT, CLIP_HASH, CLIP_TIMESTAMP,
                 CLIP_ICONCRC, CLIP_PLAINTEXTSIZE, CLIP_THUMBSIZE, CLIP_RICHSHADOWSIZE,
                 CLIP_MENUCAPTIONSIZE, CLIP_ICONSIZE, CLIP_CLIPSIZE, CLIP_PLAINTEXT, CLIP_INDEX)
             SELECT 1, '', 1, 0, '', 0, 0, 0, 0, 0, 0, 0, 'row ' || i, i + 100 FROM n;",
        )
        .unwrap();
    let source = FileSource::new(&file);
    // Places to cancel before the first item, and after each item.
    let mut places = vec![0_u32];
    source
        .read(&mut |_, item| {
            match item {
                Item::Blank => *places.last_mut().unwrap() += 1,
                _ => places.push(0),
            }
            Ok(())
        })
        .unwrap();
    assert!(places[0] >= 3, "while copying 12 MiB: {}", places[0]);
    assert!(
        places[1..].iter().any(|&blank| blank >= 3),
        "while looking through 10000 rows"
    );

    let mut calls = 0;
    let stopped = source.read(&mut |_, _| {
        calls += 1;
        Err(TransferError::Cancelled)
    });
    assert!(matches!(stopped, Err(TransferError::Cancelled)));
    assert_eq!(calls, 1);
}
