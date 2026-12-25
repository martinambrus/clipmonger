//! `plugin.toml`.

use serde::Deserialize;

use super::{Permission, Problem};

pub(super) const FILE: &str = "plugin.toml";
pub(super) const MAX_BYTES: u64 = 64 << 10;
const MAX_LOCALES: usize = 20;

/// A manifest that passed every rule a file alone can be held to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub ipc_min: u32,
    pub ipc_max: u32,
    /// Relative to the folder, with `/` between its parts.
    pub entrypoint: String,
    pub permissions: Vec<Permission>,
    pub locales: Vec<String>,
}

/// The file as written. An unknown key may be a restriction that a later
/// version knows, so it refuses the whole manifest.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    id: String,
    version: String,
    ipc_range: Range,
    entrypoint: String,
    capabilities: Vec<String>,
    #[serde(default)]
    locales: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    min: u32,
    max: u32,
}

/// The manifest in `bytes`.
///
/// # Errors
///
/// Returns the first rule that the manifest breaks.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, Problem> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Problem::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Problem::BadManifest)?;
    let written: Written = toml::from_str(text).map_err(|_| Problem::BadManifest)?;
    if !valid_id(&written.id) {
        return Err(Problem::BadId);
    }
    let version = written.version.as_bytes();
    if !(1..=32).contains(&version.len()) || !version.iter().all(|b| (b' '..=b'~').contains(b)) {
        return Err(Problem::BadManifest);
    }
    let Range { min, max } = written.ipc_range;
    if !(min..=max).contains(&1) {
        return Err(Problem::BadManifest);
    }
    if !inside(&written.entrypoint) {
        return Err(Problem::Entrypoint);
    }
    let mut permissions = Vec::new();
    for name in &written.capabilities {
        let permission = Permission::from_name(name).ok_or(Problem::UnknownCapability)?;
        if permissions.contains(&permission) {
            return Err(Problem::BadManifest);
        }
        permissions.push(permission);
    }
    check_locales(&written.locales)?;
    Ok(Manifest {
        id: written.id,
        version: written.version,
        ipc_min: min,
        ipc_max: max,
        entrypoint: written.entrypoint,
        permissions,
        locales: written.locales,
    })
}

/// Whether `id` can name a plugin, its folder and its log on every system.
#[must_use]
pub fn valid_id(id: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let first = id.split('.').next().unwrap_or_default();
    let device = matches!(first, "con" | "prn" | "aux" | "nul")
        || first
            .strip_prefix("com")
            .or_else(|| first.strip_prefix("lpt"))
            .is_some_and(|n| n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit()));
    id.len() <= 64
        && id.bytes().next().is_some_and(alnum)
        && id.bytes().all(|b| alnum(b) || b"._-".contains(&b))
        && !id.ends_with('.')
        && !id.contains("..")
        // `plugins.enabled` is the switch for all of them.
        && id != "enabled"
        && !device
}

/// Whether `path` is relative and cannot leave the folder on any system.
fn inside(path: &str) -> bool {
    !path.contains(|c: char| c == '\\' || c == ':' || c.is_control())
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn check_locales(locales: &[String]) -> Result<(), Problem> {
    let fine = locales.len() <= MAX_LOCALES
        && locales.iter().enumerate().all(|(at, tag)| {
            crate::i18n::valid_tag(tag)
                && !locales[..at]
                    .iter()
                    .any(|other| other.eq_ignore_ascii_case(tag))
        });
    if fine {
        Ok(())
    } else {
        Err(Problem::BadLocale)
    }
}
