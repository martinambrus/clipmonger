//! The made-up `ArsClip` 5.41 database of `make_arsclip_sample.py`, built the
//! same way, so that tests need no Python. Keep the two in step.

use std::path::Path;

use rusqlite::{params, Connection};

const SCHEMA: &str = "
CREATE TABLE HOTKEY (_id INTEGER PRIMARY KEY,HOTKEY_LOCATION STRING DEFAULT '',HOTKEY_KEY STRING DEFAULT '',HOTKEY_INDEX INTEGER);
CREATE TABLE HOTKEY2 (_id INTEGER PRIMARY KEY,HOTKEY_KEY STRING DEFAULT '',HOTKEY_CLIP_ID INTEGER DEFAULT 0);
CREATE TABLE PERMGROUPS (_id INTEGER PRIMARY KEY,PERMGROUPS_INDEX INTEGER DEFAULT 0,PERMGROUPS_LOCATION STRING);
CREATE TABLE INFO (_id INTEGER PRIMARY KEY,INFO_VERSION INTEGER DEFAULT 0);
CREATE TABLE CLIPS (_id INTEGER PRIMARY KEY,CLIP_PINNED INTEGER DEFAULT 0,CLIP_LOCATION TEXT NOT NULL,CLIP_FORMAT INTEGER NOT NULL,CLIP_HASH INTEGER NOT NULL,CLIP_TIMESTAMP STRING NOT NULL,CLIP_ICONCRC INTEGER NOT NULL,CLIP_PLAINTEXTSIZE INTEGER NOT NULL,CLIP_THUMBSIZE INTEGER NOT NULL,CLIP_RICHSHADOWSIZE INTEGER NOT NULL,CLIP_MENUCAPTIONSIZE INTEGER NOT NULL,CLIP_ICONSIZE INTEGER NOT NULL,CLIP_CLIPSIZE INTEGER NOT NULL,CLIP_PLAINTEXT TEXT,CLIP_THUMB BLOB,CLIP_RICHSHADOW BLOB,CLIP_MENUCAPTION TEXT,CLIP_ICON BLOB,CLIP_CLIP BLOB,CLIP_INDEX INTEGER DEFAULT 0);
INSERT INTO INFO(INFO_VERSION) VALUES(6);
";

pub const PC: &str = "SAMPLEPC";
pub const RTF: &[u8] = br"{\rtf1\ansi sample \b bold\b0}";

/// One row of `CLIPS`, the columns the script sets.
#[derive(Default, Clone, Copy)]
pub struct Row<'a> {
    pub state: i64,
    pub place: &'a str,
    pub format: i64,
    pub blob: Option<&'a [u8]>,
    pub index: i64,
    pub when: &'a str,
    pub plain: Option<&'a str>,
    pub caption: &'a str,
    pub shadow: Option<&'a [u8]>,
}

/// An empty database at `path`.
pub fn create(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db
}

/// Text as format 13 holds it.
pub fn u16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

pub fn cf_html(fragment: &str) -> Vec<u8> {
    let head = |a: usize, b: usize, c: usize, d: usize| {
        format!(
            "Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\n\
             StartFragment:{c:010}\r\nEndFragment:{d:010}\r\n"
        )
    };
    let (pre, post) = (
        "<html><body><!--StartFragment-->",
        "<!--EndFragment--></body></html>",
    );
    let (n, f) = (head(0, 0, 0, 0).len(), fragment.len());
    let end = n + pre.len() + f + post.len();
    (head(n, end, n + pre.len(), n + pre.len() + f) + pre + fragment + post).into_bytes()
}

pub fn add(db: &Connection, row: Row<'_>) {
    let int = |n: usize| i64::try_from(n).unwrap();
    let size = row.plain.map_or(0, |p| p.encode_utf16().count() * 2);
    let len = |bytes: Option<&[u8]>| int(bytes.map_or(0, <[u8]>::len));
    db.execute(
        "INSERT INTO CLIPS(CLIP_PINNED,CLIP_LOCATION,CLIP_FORMAT,CLIP_HASH,CLIP_TIMESTAMP,\
         CLIP_ICONCRC,CLIP_PLAINTEXTSIZE,CLIP_THUMBSIZE,CLIP_RICHSHADOWSIZE,\
         CLIP_MENUCAPTIONSIZE,CLIP_ICONSIZE,CLIP_CLIPSIZE,CLIP_PLAINTEXT,CLIP_RICHSHADOW,\
         CLIP_MENUCAPTION,CLIP_CLIP,CLIP_INDEX) VALUES(?,?,?,1,?,0,?,0,?,?,0,?,?,?,?,?,?)",
        params![
            row.state,
            row.place,
            row.format,
            row.when,
            int(size),
            len(row.shadow),
            int(row.caption.chars().count()),
            len(row.blob),
            row.plain,
            row.shadow,
            row.caption,
            row.blob,
            row.index,
        ],
    )
    .unwrap();
}

pub fn add_group(db: &Connection, index: i64, name: &str) {
    db.execute(
        "INSERT INTO PERMGROUPS(PERMGROUPS_INDEX,PERMGROUPS_LOCATION) VALUES(?,?)",
        params![index, name],
    )
    .unwrap();
}

/// The sample of the script.
pub fn sample(path: &Path) {
    let db = create(path);
    let first = u16z("first sample");
    let html = cf_html("<b>bold</b> žltý kôň");
    let mut picture = b"\x28\0\0\0".to_vec();
    picture.extend([0; 60]);
    let pinned = u16z("pinned sample\r\nsecond line");
    let removed = u16z("REMOVED sample, must not be imported");
    let row = |state, format, blob, index, when| Row {
        state,
        place: PC,
        format,
        blob,
        index,
        when,
        ..Row::default()
    };
    add(
        &db,
        Row {
            caption: "first sample",
            ..row(1, 13, Some(&first), 0, "2026-01-02 10:00:00")
        },
    );
    add(
        &db,
        Row {
            plain: Some("bold žltý kôň"),
            ..row(1, 513, Some(&html), 1, "2026-01-03 09:00:00")
        },
    );
    add(
        &db,
        Row {
            plain: Some("sample bold"),
            shadow: Some(RTF),
            ..row(1, 512, Some(RTF), 2, "2026-01-01 08:00:00")
        },
    );
    add(
        &db,
        Row {
            plain: Some("old plain text"),
            ..row(1, 1, None, 3, "2026-01-01 07:00:00")
        },
    );
    add(&db, row(1, 8, Some(&picture), 4, "2026-01-01 06:00:00"));
    add(&db, row(2, 13, Some(&pinned), 0, "2025-12-31 10:00:00"));
    add(&db, row(3, 13, Some(&removed), 0, "2025-12-30 10:00:00"));
    for (index, name) in (0..).zip(["Sample group", "Empty group"]) {
        add_group(&db, index, name);
    }
    let (signature, tagged) = (u16z("Kind regards,\r\nA. Sample"), u16z("[SAMPLETAG]text"));
    for (place, text, caption) in [
        ("Sample group", &signature, "Signature"),
        ("Unlisted group", &tagged, "A macro"),
    ] {
        add(
            &db,
            Row {
                place,
                caption,
                ..row(4, 13, Some(text), 0, "2025-01-01 00:00:00")
            },
        );
    }
}
