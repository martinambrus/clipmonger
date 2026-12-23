//! What the import tests share: a throwaway profile and an open policy.

#![allow(dead_code)] // each test binary uses its own part

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clipmonger_core::config::MonitorConfig;
use clipmonger_core::model::{Clip, Rev};
use clipmonger_core::policy::Limits;
use clipmonger_core::store::Store;
use clipmonger_core::transfer::import::{apply, plan, Policy, Summary};
use clipmonger_core::transfer::source::FileSource;
use clipmonger_core::transfer::TransferError;
use rusqlite::Connection;
use uuid::Uuid;

pub static COUNTER: AtomicU64 = AtomicU64::new(0);

pub const UTF8: &str = "text/plain;charset=utf-8";
pub const DAY: i64 = 86_400_000;
/// Payloads over this are stored as files.
pub const INLINE: usize = 256 * 1024;

pub fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// A test folder, removed when the test that made it ends.
pub struct TestDir(pub PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The store is declared first, so it drops before its folder is removed.
pub struct Profile {
    pub store: Store,
    pub dir: TestDir,
}

pub fn profile(tag: &str) -> Profile {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("cm-import-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = TestDir(dir);
    let store = Store::open(&dir.0.join("profile")).expect("open store");
    Profile { store, dir }
}

pub fn payloads(list: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    list.iter()
        .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
        .collect()
}

impl Profile {
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    pub fn file(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    pub fn db(&self) -> Connection {
        Connection::open(self.path("profile").join("clipstore.sqlite3")).unwrap()
    }

    /// A clip as capture stores it.
    pub fn add(&self, at: i64, list: &[(&str, &[u8])]) -> Uuid {
        let id = Uuid::now_v7();
        let payloads = payloads(list);
        let (preview, search_text) =
            clipmonger_core::plain_text::preview_and_search_text(&payloads);
        let clip = Clip {
            id,
            created_ms: at - 1,
            source_app: None,
            source_os: "linux".to_string(),
            pinned: false,
            removed: false,
            preview,
            search_text,
            formats: Vec::new(),
            bytes_total: payloads.iter().map(|p| p.1.len() as u64).sum(),
            content_hash: String::new(),
            rev: Rev {
                wall_ms: at,
                dev: "device".to_string(),
                ctr: 0,
            },
            last_used_ms: at,
            origin_dev: "device".to_string(),
            origin: "test".to_string(),
        };
        self.store.insert_clip(&clip, &payloads).unwrap();
        id
    }

    pub fn text(&self, at: i64, text: &str) -> Uuid {
        self.add(at, &[(UTF8, text.as_bytes())])
    }

    /// Live clips, newest first.
    pub fn clips(&self) -> Vec<Clip> {
        self.store.list_history(10_000, 0, false).unwrap()
    }

    /// Their previews, newest first.
    pub fn texts(&self) -> Vec<String> {
        self.clips().into_iter().map(|c| c.preview).collect()
    }

    /// Every row of every table, and every blob file.
    pub fn snapshot(&self) -> (Vec<String>, BTreeMap<String, Vec<u8>>) {
        let db = self.db();
        let tables: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut rows = Vec::new();
        for table in tables {
            let mut stmt = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = stmt.column_count();
            let mut found = stmt.query([]).unwrap();
            while let Some(row) = found.next().unwrap() {
                let values: Vec<String> = (0..columns)
                    .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                    .collect();
                rows.push(format!("{table}: {}", values.join(" | ")));
            }
        }
        (rows, self.blobs())
    }

    pub fn blobs(&self) -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(self.path("profile").join("blobs"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    }

    pub fn intents(&self) -> i64 {
        self.db()
            .query_row("SELECT COUNT(*) FROM blob_intents", [], |r| r.get(0))
            .unwrap()
    }
}

/// The parts of a [`Policy`], open to change.
pub struct Rules {
    pub limits: Limits,
    pub monitor: MonitorConfig,
    pub ignore: Vec<String>,
    pub reserved: Vec<String>,
    pub drop_source: bool,
}

pub const NO_LIMITS: Limits = Limits {
    max_items: u64::MAX,
    max_images: 0,
    max_store_bytes: u64::MAX,
    max_age_days: 0,
};

pub fn rules() -> Rules {
    Rules {
        limits: NO_LIMITS,
        monitor: MonitorConfig::default(),
        ignore: Vec::new(),
        reserved: Vec::new(),
        drop_source: false,
    }
}

impl Rules {
    pub fn with<T>(&self, run: impl FnOnce(&Policy<'_>) -> T) -> T {
        let wants = |mime: &str| !mime.starts_with("application/");
        let admit = |app: Option<&str>, payloads: &mut Vec<(String, Vec<u8>)>| {
            if app == Some("banned") {
                return Err("banned program");
            }
            if app == Some("no-html") {
                payloads.retain(|p| p.0 != "text/html");
            }
            Ok(())
        };
        // Upper case, the parts in order; a chord ends in a key.
        let chord = |raw: &str| {
            let mut parts: Vec<String> = raw.split('+').map(|p| p.trim().to_uppercase()).collect();
            if parts.len() < 2 || parts.iter().any(String::is_empty) {
                return None;
            }
            let last = parts.len() - 1;
            parts[..last].sort();
            Some(parts.join("+"))
        };
        run(&Policy {
            limits: self.limits,
            monitor: &self.monitor,
            ignore_patterns: &self.ignore,
            wants: &wants,
            admit: &admit,
            chord: &chord,
            reserved_chords: &self.reserved,
            drop_source: self.drop_source,
        })
    }

    pub fn try_plan(&self, to: &Profile, file: &Path) -> Result<Summary, TransferError> {
        let source = FileSource::new(file);
        self.with(|policy| plan(&to.store, &source, policy, &mut |_, _| true))
    }

    pub fn plan(&self, to: &Profile, file: &Path) -> Summary {
        self.try_plan(to, file).unwrap()
    }

    /// Plan, then apply what was planned; the store may then be purged by
    /// retention of nothing.
    pub fn import(&self, to: &Profile, file: &Path) -> Summary {
        let planned = self.plan(to, file);
        let source = FileSource::new(file);
        let done = self
            .with(|policy| {
                apply(&to.store, &source, &planned.digest, policy, &mut |_, _| {
                    true
                })
            })
            .unwrap();
        assert_eq!(done, planned, "the plan differs from what was done");
        assert_eq!(to.store.enforce_retention(&self.limits).unwrap(), 0);
        assert_eq!(to.intents(), 0);
        done
    }
}
