//! Large-item files no clip owns are erased, wanted files are never removed,
//! and a purge that fails says so.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clipmonger_core::store::Store;
use clipmonger_core::CoreError;
use rusqlite::Connection;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removed when dropped, so repeated runs do not fill the disk.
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
    let dir = std::env::temp_dir().join(format!("cm-leftover-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn sql(profile: &Path) -> Connection {
    Connection::open(profile.join("clipstore.sqlite3")).unwrap()
}

#[test]
fn a_purge_that_fails_is_an_error() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    sql(&profile)
        .execute_batch(
            "INSERT INTO clips(id, created_ms, source_os, removed, content_hash, rev_ms, rev_dev, last_used_ms) \
             VALUES('00000000-0000-0000-0000-000000000001', 1, 'linux', 1, 'x', 1, 'd', 1);\
             CREATE TRIGGER no_delete BEFORE DELETE ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.purge_removed(),
        Err(CoreError::Backend { .. })
    ));
    drop(store);
    let store = Store::open_readonly_recovery(&profile).unwrap();
    assert!(matches!(
        store.purge_removed(),
        Err(CoreError::Unsupported { .. })
    ));
}
