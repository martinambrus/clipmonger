//! Macro clips, hotkey-only groups and ordering through export and import,
//! `ArsClip`'s included.

mod transfer_rig;

#[path = "data/arsclip_sample.rs"]
#[allow(dead_code)] // the full sample is for transfer_arsclip
mod arsclip_sample;

use std::io::Read as _;

use arsclip_sample::{add, add_group, create, u16z, Row};
use clipmonger_core::model::PermanentKind;
use clipmonger_core::transfer::export::{export, ExportOptions, Permanents};
use clipmonger_core::transfer::import::HotkeyProblem;
use transfer_rig::{profile, rules, Profile};

/// The side tables as the store makes them, so that a test can place rows.
const SIDE_TABLES: &str = "
CREATE TABLE IF NOT EXISTS perm_extras(id TEXT PRIMARY KEY REFERENCES permanents(id) ON DELETE CASCADE, pos INTEGER, run_in_shell INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS perm_group_order(name TEXT PRIMARY KEY REFERENCES perm_groups(name) ON DELETE CASCADE, pos INTEGER);
";

/// `(group, name, kind)` in the order listed.
fn clips(of: &Profile) -> Vec<(String, String, PermanentKind)> {
    of.store
        .list_permanents(None)
        .unwrap()
        .into_iter()
        .map(|p| (p.group, p.name, p.kind))
        .collect()
}

fn groups(of: &Profile) -> Vec<(String, bool)> {
    of.store
        .list_perm_groups()
        .unwrap()
        .into_iter()
        .map(|g| (g.name, g.system))
        .collect()
}

fn row(group: &str, name: &str, kind: PermanentKind) -> (String, String, PermanentKind) {
    (group.to_string(), name.to_string(), kind)
}

#[test]
fn export_and_import_keep_kind_hidden_groups_and_order() {
    use PermanentKind::{Macro, Paste};
    let from = profile("macro-from");
    for (group, name) in [
        ("Zed", "z1"),
        ("Zed", "z2"),
        ("_System", "s"),
        ("Alpha", "a"),
    ] {
        let body = format!("body {name}");
        from.store
            .create_permanent(group, name, None, &body)
            .unwrap();
    }
    let db = from.db();
    db.execute_batch(SIDE_TABLES).unwrap();
    db.execute_batch(
        "UPDATE permanents SET kind='Macro' WHERE name IN ('z2','s');
         UPDATE perm_groups SET system=1 WHERE name='_System';
         INSERT INTO perm_group_order VALUES('Zed',0),('_System',1),('Alpha',2);
         INSERT INTO perm_extras SELECT id, 0, 1 FROM permanents WHERE name='z2';
         INSERT INTO perm_extras SELECT id, 1, 0 FROM permanents WHERE name='z1';",
    )
    .unwrap();
    let file = from.path("out.zip");
    let options = ExportOptions {
        permanents: Permanents::All,
        ..ExportOptions::default()
    };
    let done = export(&from.store, &file, &options, &mut |_, _| true).unwrap();
    assert_eq!((done.permanents, done.skipped.not_paste), (4, 0));
    let mut lines = String::new();
    zip::ZipArchive::new(std::fs::File::open(&file).unwrap())
        .unwrap()
        .by_name("permanents.jsonl")
        .unwrap()
        .read_to_string(&mut lines)
        .unwrap();
    assert!(!lines.contains("run_in_shell"));

    let to = profile("macro-to");
    to.store.create_permanent("Mine", "m", None, "m").unwrap();
    let rules = rules();
    let done = rules.import(&to, &file);
    assert_eq!(done.permanents.new, 4, "{done:?}");
    let expected = [
        row("Mine", "m", Paste),
        row("Zed", "z2", Macro),
        row("Zed", "z1", Paste),
        row("_System", "s", Macro),
        row("Alpha", "a", Paste),
    ];
    assert_eq!(clips(&to), expected);
    assert_eq!(
        groups(&to),
        [
            ("Mine", false),
            ("Zed", false),
            ("_System", true),
            ("Alpha", false)
        ]
        .map(|(n, s)| (n.to_string(), s))
    );
    let ticked: i64 = to
        .db()
        .query_row(
            "SELECT COUNT(*) FROM perm_extras WHERE run_in_shell!=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ticked, 0);
    let again = rules.import(&to, &file);
    assert_eq!((again.permanents.new, again.permanents.duplicate), (0, 4));
    assert_eq!(clips(&to), expected);
}

#[test]
fn imported_clips_follow_the_existing_ones_in_file_order() {
    use PermanentKind::{Macro, Paste};
    let to = profile("macro-append");
    to.store.create_permanent("G", "m", None, "m").unwrap();
    // The group record follows its clips.
    let file = to.file(
        "in.jsonl",
        concat!(
            r#"{"type":"permanent","group":"H","name":"z","text":"[KEYS]","kind":"macro","hotkey":"shift+a"}"#,
            "\n",
            r#"{"type":"permanent","group":"G","name":"b","text":"b"}"#,
            "\n",
            r#"{"type":"permanent","group":"G","name":"a","text":"a","kind":"paste"}"#,
            "\n",
            r#"{"type":"group","name":"H","system":true}"#,
            "\n",
        ),
    );
    let done = rules().import(&to, &file);
    assert_eq!(done.permanents.new, 3, "{done:?}");
    assert_eq!(done.hotkeys_dropped.items[0].why, HotkeyProblem::Unsafe);
    assert!(done.unknown_fields.is_empty(), "{done:?}");
    assert_eq!(
        clips(&to),
        [
            row("G", "m", Paste),
            row("G", "b", Paste),
            row("G", "a", Paste),
            row("H", "z", Macro),
        ]
    );
    assert_eq!(
        groups(&to),
        [("G".to_string(), false), ("H".to_string(), true)]
    );
}

#[test]
fn arsclip_macros_and_hidden_clips() {
    use PermanentKind::{Macro, Paste};
    for listed in [true, false] {
        let to = profile("macro-arsclip");
        let file = to.path("arsclip.db");
        let db = create(&file);
        let mut order = vec!["Macros", "_Clip Menu"];
        if listed {
            order.push("_System");
        }
        for (index, name) in (0..).zip(order) {
            add_group(&db, index, name);
        }
        let rows = [
            ("Macros", "plain", "[KEYS][TAB]", Macro),
            ("Macros", "lines", "[keys=\"ignorenl\"]x", Macro),
            ("Macros", "asks", "[KEYS][PROMPT=\"a\"]", Macro),
            ("Macros", "todo", "[TODO] buy milk", Paste),
            (
                "_Clip Menu",
                "menu",
                "[INDEX=$i][TOCLIPBOARD=$i][PASTEDEFAULT]",
                Macro,
            ),
            ("_System", "search", "[KEYS][RUN]x [CLIPBRD]", Macro),
            ("_System", "sys", "plain", Paste),
        ];
        for (index, (group, caption, text, _)) in (0..).zip(rows) {
            let blob = u16z(text);
            add(
                &db,
                Row {
                    state: 4,
                    place: group,
                    format: 13,
                    blob: Some(&blob),
                    index,
                    when: "2025-01-01 00:00:00",
                    caption,
                    ..Row::default()
                },
            );
        }
        drop(db);
        let done = rules().import(&to, &file);
        assert_eq!(done.permanents.new, 7, "{done:?}");
        assert_eq!(
            done.messages,
            [
                "permanent clips imported as macros: 5",
                "macros using commands that Clipmonger does not run as written: 2",
                "hotkey-only permanent clips imported without a hotkey: 2",
            ]
        );
        for (group, name, _, kind) in rows {
            assert!(
                clips(&to).contains(&row(group, name, kind)),
                "{name}: {:?}",
                clips(&to)
            );
        }
        let mut found = groups(&to);
        found.sort();
        assert_eq!(
            found,
            [("Macros", false), ("_Clip Menu", false), ("_System", true)]
                .map(|(n, s)| (n.to_string(), s))
        );
    }
}

/// The search macro `ArsClip` comes with runs as written.
#[test]
fn the_arsclip_search_macro_counts_as_working() {
    let to = profile("macro-search");
    let file = to.path("arsclip.db");
    let db = create(&file);
    add_group(&db, 0, "Macros");
    let blob = u16z("[KEYS][COPYWAIT=2000][RUN]http://www.google.com/search?q=[CLIPBRDCURRENT]");
    add(
        &db,
        Row {
            state: 4,
            place: "Macros",
            format: 13,
            blob: Some(&blob),
            index: 0,
            when: "2025-01-01 00:00:00",
            caption: "search",
            ..Row::default()
        },
    );
    drop(db);
    let done = rules().import(&to, &file);
    assert_eq!(done.messages, ["permanent clips imported as macros: 1"]);
}
