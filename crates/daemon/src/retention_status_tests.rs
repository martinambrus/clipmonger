//! `status` says when the history limits could not be applied.

use crate::capture_rules_tests::{report_text, state};
use crate::DaemonState;
use serde_json::{json, Value};

fn sql(profile: &std::path::Path, batch: &str) {
    rusqlite::Connection::open(profile.join("clipstore.sqlite3"))
        .unwrap()
        .execute_batch(batch)
        .unwrap();
}

fn failed(state: &DaemonState) -> Value {
    state.handle("status", &json!({})).unwrap()["retention_failed"].clone()
}

#[test]
fn status_names_a_retention_failure_until_a_later_success() {
    let (dir, state) = state("retention-status", json!([]));
    assert_eq!(failed(&state), false);
    assert!(report_text(&state, &["editor"], "first"));
    state.config.lock().unwrap().history.max_items = 1;
    sql(
        &dir,
        "CREATE TRIGGER keep_all BEFORE DELETE ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;
         CREATE TRIGGER keep_live BEFORE UPDATE OF removed ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;",
    );
    // The capture path.
    assert!(report_text(&state, &["editor"], "second"));
    assert_eq!(failed(&state), true);
    sql(&dir, "DROP TRIGGER keep_all; DROP TRIGGER keep_live;");
    state.enforce_retention_now().unwrap();
    assert_eq!(failed(&state), false);
    // The scheduled run.
    state.config.lock().unwrap().history.max_items = 10;
    assert!(report_text(&state, &["editor"], "third"));
    sql(
        &dir,
        "CREATE TRIGGER keep_all BEFORE DELETE ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;
         CREATE TRIGGER keep_live BEFORE UPDATE OF removed ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;",
    );
    state.config.lock().unwrap().history.max_items = 1;
    assert!(state.enforce_retention_now().is_err());
    assert_eq!(failed(&state), true);
    sql(&dir, "DROP TRIGGER keep_all; DROP TRIGGER keep_live;");
    assert!(report_text(&state, &["editor"], "fourth"));
    assert_eq!(failed(&state), false);
}
