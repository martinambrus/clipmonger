//! The one place that opens a connection to a history database, so that the
//! key is always set before the first statement that reads the file.

use std::path::Path;

use age::secrecy::zeroize::Zeroizing;
use rusqlite::{Connection, OpenFlags};

use crate::key_file::DataKey;

/// `Connection::open_with_flags`, keyed when `key` is given.
pub(crate) fn open(
    db: &Path,
    flags: OpenFlags,
    key: Option<&DataKey>,
) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(db, flags)?;
    match key {
        Some(key) => {
            let literal = key.sql_literal();
            // The literal holds only hex digits and its own single quotes.
            let pragma = Zeroizing::new(format!("PRAGMA key = \"{}\"", literal.as_str()));
            conn.execute_batch(&pragma)?;
        }
        // SQLCipher builds keep temporary data in memory. A plain history has
        // nothing to hide there, and VACUUM would copy all of it into memory.
        None => conn.execute_batch("PRAGMA temp_store=FILE")?,
    }
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp_folder::TempFolder;

    fn temp_store(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA temp_store", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn plain_connections_keep_temporary_data_in_files() {
        let dir = TempFolder::new("cm-dbopen").unwrap();
        let db = dir.path().join("plain.sqlite3");
        let conn = open(&db, OpenFlags::default(), None).unwrap();
        assert_eq!(temp_store(&conn), 1);
        conn.execute_batch("CREATE TABLE t(x)").unwrap();
        drop(conn);
        assert!(std::fs::read(&db)
            .unwrap()
            .starts_with(b"SQLite format 3\0"));
        let read_only = open(&db, OpenFlags::SQLITE_OPEN_READ_ONLY, None).unwrap();
        assert_eq!(temp_store(&read_only), 1);
    }

    #[test]
    fn keyed_connections_encrypt_and_keep_temporary_data_in_memory() {
        let dir = TempFolder::new("cm-dbopen").unwrap();
        let db = dir.path().join("keyed.sqlite3");
        let key = DataKey::generate().unwrap();
        let conn = open(&db, OpenFlags::default(), Some(&key)).unwrap();
        // 0 is the build's own default, which for SQLCipher is memory.
        assert_eq!(temp_store(&conn), 0);
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('clip text');")
            .unwrap();
        drop(conn);
        let raw = std::fs::read(&db).unwrap();
        assert!(!raw.starts_with(b"SQLite format 3\0"));
        assert!(!raw.windows(9).any(|w| w == b"clip text"));
        let count = |key: Option<&DataKey>| {
            open(&db, OpenFlags::default(), key)?
                .query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
        };
        assert_eq!(count(Some(&key)).unwrap(), 1);
        for wrong in [None, Some(&DataKey::generate().unwrap())] {
            let error = count(wrong).unwrap_err();
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::NotADatabase)
            );
        }
    }
}
