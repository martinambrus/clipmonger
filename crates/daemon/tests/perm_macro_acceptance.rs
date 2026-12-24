//! Macro clips, hotkey-only groups and ordering through `permanent.*`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use clipmonger_core::Store;
use clipmonger_daemon::DaemonState;
use rusqlite::Connection;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A test profile, removed when the test that made it ends.
struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fresh(tag: &str) -> (TestDir, DaemonState) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("cm-perm-macro-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir).expect("open store");
    (TestDir(dir), DaemonState::new(store))
}

#[allow(clippy::needless_pass_by_value)] // callers pass `json!` literals
fn call(state: &DaemonState, method: &str, params: Value) -> Value {
    state
        .handle(method, &params)
        .unwrap_or_else(|e| panic!("{method}: {e:?}"))
}

fn create(state: &DaemonState, group: &str, name: &str) -> Value {
    call(
        state,
        "permanent.create",
        json!({"group": group, "name": name, "body": "b"}),
    )["permanent"]
        .clone()
}

fn list(state: &DaemonState) -> Vec<Value> {
    call(state, "permanent.list", json!({}))["permanents"]
        .as_array()
        .unwrap()
        .clone()
}

fn names(state: &DaemonState) -> Vec<String> {
    list(state)
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect()
}

fn groups(state: &DaemonState) -> Vec<(String, bool)> {
    call(state, "permanent.groups", json!({}))["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["name"].as_str().unwrap().to_string(),
                g["system"].as_bool().unwrap(),
            )
        })
        .collect()
}

fn db(dir: &TestDir) -> Connection {
    let db = Connection::open(dir.0.join("clipstore.sqlite3")).unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    db
}

fn count(dir: &TestDir, table: &str) -> i64 {
    db(dir)
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn hotkeys(dir: &TestDir) -> Vec<String> {
    Store::open(&dir.0)
        .unwrap()
        .permanent_hotkeys()
        .unwrap()
        .into_iter()
        .map(|(_, chord)| chord)
        .collect()
}

#[test]
fn macro_is_created_listed_updated_and_bound() {
    let (dir, state) = fresh("crud");
    let made = call(
        &state,
        "permanent.create",
        json!({"group": "Work", "name": "M", "body": "[KEYS][TAB]", "kind": "Macro",
               "hotkey": "ctrl+alt+m", "run_in_shell": true}),
    )["permanent"]
        .clone();
    assert_eq!(made["kind"], "Macro");
    assert_eq!(made["run_in_shell"], true);
    let listed = list(&state);
    assert_eq!(listed[0]["kind"], "Macro");
    assert_eq!(listed[0]["run_in_shell"], true);
    assert_eq!(hotkeys(&dir), ["ctrl+alt+m"]);

    let mut edited = listed[0].clone();
    edited["body"] = json!("[KEYS][ENTER]");
    edited["run_in_shell"] = json!(false);
    assert_eq!(
        call(&state, "permanent.update", json!({"permanent": edited}))["updated"],
        true
    );
    let listed = list(&state);
    assert_eq!(
        (
            &listed[0]["kind"],
            &listed[0]["body"],
            &listed[0]["run_in_shell"]
        ),
        (&json!("Macro"), &json!("[KEYS][ENTER]"), &Value::Null)
    );
    assert_eq!(hotkeys(&dir), ["ctrl+alt+m"]);
}

#[test]
fn system_kind_is_refused_and_hidden_groups_are_made() {
    let (_dir, state) = fresh("system");
    let err = state
        .handle(
            "permanent.create",
            &json!({"group": "W", "name": "n", "body": "b", "kind": "System"}),
        )
        .expect_err("System is not a kind to create");
    assert_eq!(err.code, "config", "{err:?}");
    assert_eq!(list(&state), [] as [Value; 0]);
    call(
        &state,
        "permanent.group_create",
        json!({"name": "_System", "system": true}),
    );
    call(&state, "permanent.group_create", json!({"name": "Shown"}));
    assert_eq!(
        groups(&state),
        [("Shown".to_string(), false), ("_System".to_string(), true)]
    );
}

#[test]
fn moves_reorder_and_persist() {
    let (dir, state) = fresh("move");
    let a = create(&state, "G", "a")["id"].clone();
    create(&state, "G", "b");
    let c = create(&state, "G", "c")["id"].clone();
    create(&state, "H", "d");
    let moved = |id: &Value, up: bool| {
        call(&state, "permanent.move", json!({"id": id, "up": up}))["moved"].clone()
    };
    assert_eq!(moved(&c, true), true);
    assert_eq!(names(&state), ["a", "c", "b", "d"]);
    assert_eq!(moved(&a, true), false, "already first");
    assert_eq!(moved(&a, false), true);
    assert_eq!(names(&state), ["c", "a", "b", "d"]);
    // A clip without a position goes after the placed ones.
    create(&state, "G", "0");
    assert_eq!(names(&state), ["c", "a", "b", "0", "d"]);
    assert_eq!(
        call(
            &state,
            "permanent.group_move",
            json!({"name": "H", "up": true})
        )["moved"],
        true
    );
    assert_eq!(names(&state), ["d", "c", "a", "b", "0"]);
    assert_eq!(
        groups(&state).into_iter().map(|g| g.0).collect::<Vec<_>>(),
        ["H", "G"]
    );
    drop(state);
    let store = Store::open(&dir.0).unwrap();
    let kept: Vec<_> = store
        .list_permanents(None)
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(kept, ["d", "c", "a", "b", "0"]);
}

/// Release 0.5.0 knows nothing of the side tables: its statements must leave
/// macro rows as they are and take the side rows with them.
#[test]
fn older_statements_keep_macros_and_cascade() {
    let (dir, state) = fresh("old");
    for name in ["a", "b"] {
        call(
            &state,
            "permanent.create",
            json!({"group": "G", "name": name, "body": "[KEYS]", "kind": "Macro",
                   "run_in_shell": true}),
        );
    }
    let id = list(&state)[1]["id"].as_str().unwrap().to_string();
    call(&state, "permanent.move", json!({"id": id, "up": true}));
    call(&state, "permanent.group_create", json!({"name": "Z"}));
    call(
        &state,
        "permanent.group_move",
        json!({"name": "Z", "up": true}),
    );
    assert_eq!(
        (count(&dir, "perm_extras"), count(&dir, "perm_group_order")),
        (2, 2)
    );
    let conn = db(&dir);
    conn.execute(
        "UPDATE permanents SET grp='G', name='b2', hotkey=NULL, body='x', js=NULL, rev_ms=2, \
         rev_dev='old', rev_ctr=3 WHERE id=?1",
        [&id],
    )
    .unwrap();
    conn.execute(
        "INSERT OR IGNORE INTO perm_groups(name, system) VALUES('G', 0)",
        [],
    )
    .unwrap();
    let kind: String = conn
        .query_row("SELECT kind FROM permanents WHERE id=?1", [&id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(kind, "Macro");
    assert_eq!(names(&state), ["b2", "a"]);
    conn.execute("DELETE FROM permanents WHERE id=?1", [&id])
        .unwrap();
    assert_eq!(count(&dir, "perm_extras"), 1);
    conn.execute("DELETE FROM perm_groups WHERE name='Z'", [])
        .unwrap();
    assert_eq!(count(&dir, "perm_group_order"), 1);
    assert_eq!(list(&state)[0]["kind"], "Macro");
}

/// Pins behaviour that holds without the side tables too.
#[test]
fn store_without_side_tables_lists_read_only_too() {
    let (dir, state) = fresh("bare");
    create(&state, "B", "y");
    create(&state, "A", "x");
    drop(state);
    db(&dir)
        .execute_batch("DROP TABLE IF EXISTS perm_extras; DROP TABLE IF EXISTS perm_group_order;")
        .unwrap();
    let store = Store::open_readonly_recovery(&dir.0).unwrap();
    let listed: Vec<_> = store
        .list_permanents(None)
        .unwrap()
        .into_iter()
        .map(|p| (p.name, p.id))
        .collect();
    assert_eq!(listed[0].0, "x");
    assert_eq!(store.list_permanents(Some("B")).unwrap().len(), 1);
    assert_eq!(store.permanent_index(None).unwrap().len(), 2);
    assert_eq!(store.list_perm_groups().unwrap()[0].name, "A");
    assert_eq!(store.get_permanent(listed[0].1).unwrap().unwrap().name, "x");
    assert_eq!(store.permanent_hotkeys().unwrap().len(), 0);
}
