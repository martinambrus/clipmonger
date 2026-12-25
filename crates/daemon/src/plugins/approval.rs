//! Which plugin folders the user said yes to on this computer: one line per
//! plugin in a file of its own, so that no export or backup carries it.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::macro_approval::{machine_id, read, remove, replace};

const FILE: &str = "plugin-approvals";
const REVOKED: &str = "revoked";
/// The file is read and replaced whole.
static WRITE: Mutex<()> = Mutex::new(());

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Approval {
    No,
    /// The folder changed after a yes.
    Revoked,
    Fingerprint(String),
}

pub(super) fn get(profile: &Path, id: &str) -> Approval {
    let text = read(profile, FILE);
    let line = text
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(other, _)| *other == id);
    match line {
        None => Approval::No,
        Some((_, REVOKED)) => Approval::Revoked,
        Some((_, fingerprint)) => Approval::Fingerprint(fingerprint.to_string()),
    }
}

fn set(profile: &Path, id: &str, value: Option<&str>) -> std::io::Result<()> {
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let old = read(profile, FILE);
    let mut new: String = old
        .lines()
        .filter(|line| line.split_once(' ').is_some_and(|(other, _)| other != id))
        .flat_map(|line| [line, "\n"])
        .collect();
    if let Some(value) = value {
        new.extend([id, " ", value, "\n"]);
    }
    if new == old {
        return Ok(());
    }
    replace(profile, FILE, &new)
}

pub(super) fn approve(profile: &Path, id: &str, fingerprint: &str) -> std::io::Result<()> {
    set(profile, id, Some(fingerprint))
}

pub(super) fn revoke(profile: &Path, id: &str) {
    // Without the mark a folder put back as it was would run again.
    if set(profile, id, Some(REVOKED)).is_err() {
        let _ = forget_all(profile);
    }
}

pub(super) fn forget(profile: &Path, id: &str) -> std::io::Result<()> {
    set(profile, id, None)
}

pub(super) fn forget_all(profile: &Path) -> std::io::Result<()> {
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    remove(profile, FILE)
}

/// The fingerprint of the folder as it is now, where this computer has one.
pub(super) fn fingerprint(
    folder: &Path,
) -> Result<(String, clipmonger_core::plugin::Package), clipmonger_core::plugin::Problem> {
    let machine = machine_id().ok_or(clipmonger_core::plugin::Problem::Unreadable)?;
    clipmonger_core::plugin::fingerprint(folder, &machine)
}
