//! A plugin folder: walked without following links, held to its limits,
//! fingerprinted and installed.

use std::fmt::Write as _;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest as _, Sha256};

use super::manifest::{self, Manifest};
use super::{parse_manifest, valid_id, InstallError, Package, Problem};

const MAX_FILES: usize = 500;
/// Empty folders cost a walk as much as files do.
const MAX_FOLDERS: usize = 500;
const MAX_BYTES: u64 = 64 << 20;
const MAX_DEPTH: usize = 8;
pub(super) const MAX_LOCALE: u64 = 64 << 10;
const MAX_LISTED: usize = 100;
/// Finder writes it into a folder that is looked at, so it says nothing about
/// the plugin: no change of it counts, and it is neither copied nor started.
const FINDER_FILE: &str = ".DS_Store";

/// What a walk found, both lists sorted by relative path.
struct Tree {
    folders: Vec<String>,
    files: Vec<Found>,
}

struct Found {
    /// Relative to the folder, with `/` between its parts.
    name: String,
    path: PathBuf,
    meta: Metadata,
}

impl Tree {
    fn file(&self, name: &str) -> Option<&Found> {
        self.files.iter().find(|file| file.name == name)
    }
}

/// `folder` as an absolute path without a trailing separator, which would make
/// the system follow a link that the path ends in.
fn normal(folder: &Path) -> Result<PathBuf, Problem> {
    let path = std::path::absolute(folder).map_err(|_| Problem::Unreadable)?;
    Ok(path.components().collect())
}

fn walk(root: &Path) -> Result<Tree, Problem> {
    let meta = fs::symlink_metadata(root).map_err(|_| Problem::Unreadable)?;
    if meta.is_symlink() {
        return Err(Problem::Link);
    }
    if !meta.is_dir() {
        return Err(Problem::Unreadable);
    }
    let mut tree = Tree {
        folders: Vec::new(),
        files: Vec::new(),
    };
    let mut bytes = 0_u64;
    let mut pending = vec![(root.to_path_buf(), String::new(), 1)];
    while let Some((folder, prefix, depth)) = pending.pop() {
        for entry in fs::read_dir(folder).map_err(|_| Problem::Unreadable)? {
            let entry = entry.map_err(|_| Problem::Unreadable)?;
            let own = entry.file_name().into_string();
            let name = format!("{prefix}{}", own.map_err(|_| Problem::Unreadable)?);
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| Problem::Unreadable)?;
            if meta.is_symlink() {
                return Err(Problem::Link);
            }
            if depth > MAX_DEPTH {
                return Err(Problem::TooLarge);
            }
            if meta.is_dir() {
                if tree.folders.len() == MAX_FOLDERS {
                    return Err(Problem::TooManyFiles);
                }
                pending.push((path, format!("{name}/"), depth + 1));
                tree.folders.push(name);
            } else if meta.is_file() {
                if entry.file_name() == FINDER_FILE {
                    continue;
                }
                if tree.files.len() == MAX_FILES {
                    return Err(Problem::TooManyFiles);
                }
                bytes = bytes.saturating_add(meta.len());
                if bytes > MAX_BYTES {
                    return Err(Problem::TooLarge);
                }
                tree.files.push(Found { name, path, meta });
            } else {
                return Err(Problem::Unreadable);
            }
        }
    }
    tree.folders.sort_unstable();
    tree.files.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(tree)
}

/// The content of the regular file at `path`, at most `limit` bytes. A link or
/// a pipe put there since the walk is neither followed nor waited for.
pub(super) fn read(path: &Path, limit: u64) -> Result<Vec<u8>, Problem> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    // FILE_FLAG_OPEN_REPARSE_POINT: a link is opened as itself.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
    let file = options.open(path).map_err(|_| Problem::Unreadable)?;
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Err(Problem::Unreadable);
    }
    let mut content = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut content)
        .map_err(|_| Problem::Unreadable)?;
    if content.len() as u64 > limit {
        return Err(Problem::TooLarge);
    }
    Ok(content)
}

/// The manifest of `tree` and the bytes it was parsed from.
fn manifest_of(tree: &Tree) -> Result<(Manifest, Vec<u8>), Problem> {
    let file = tree.file(manifest::FILE).ok_or(Problem::BadManifest)?;
    let bytes = read(&file.path, manifest::MAX_BYTES)?;
    Ok((parse_manifest(&bytes)?, bytes))
}

fn executable(meta: &Metadata) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

/// The program of `manifest`. It is looked up among the files of the walk, so
/// its name cannot lead anywhere else.
fn entry_point(root: &Path, tree: &Tree, manifest: &Manifest) -> Result<PathBuf, Problem> {
    let name = &manifest.entrypoint;
    let mut found = tree.file(name);
    if cfg!(windows) && found.is_none() && Path::new(name).extension().is_none() {
        found = tree.file(&format!("{name}.exe"));
    }
    let found = found
        .filter(|file| executable(&file.meta))
        .ok_or(Problem::Entrypoint)?;
    let mut path = root.to_path_buf();
    path.extend(found.name.split('/'));
    Ok(path)
}

/// Hold the walked folder to what its manifest says, under the name `name`.
fn check(root: &Path, name: &str, tree: &Tree, manifest: Manifest) -> Result<Package, Problem> {
    if manifest.id != name {
        return Err(Problem::IdMismatch);
    }
    let entrypoint = entry_point(root, tree, &manifest)?;
    for locale in &manifest.locales {
        let file = tree
            .file(&format!("locales/{locale}.toml"))
            .ok_or(Problem::BadLocale)?;
        if file.meta.len() > MAX_LOCALE {
            return Err(Problem::TooLarge);
        }
    }
    Ok(Package {
        manifest,
        entrypoint,
    })
}

fn name_of(folder: &Path) -> &str {
    folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

/// Everything about the plugin in `folder`, which is named after its id.
///
/// # Errors
///
/// Returns why the folder is not a plugin.
pub fn inspect(folder: &Path) -> Result<Package, Problem> {
    let root = normal(folder)?;
    inspect_as(&root, name_of(&root))
}

fn inspect_as(root: &Path, name: &str) -> Result<Package, Problem> {
    let tree = walk(root)?;
    let (manifest, _) = manifest_of(&tree)?;
    check(root, name, &tree, manifest)
}

/// [`inspect`] and a SHA-256 over `machine`, the id and every file with its
/// name, so that an approval holds for exactly this content on this computer.
///
/// # Errors
///
/// Returns why the folder is not a plugin.
pub fn fingerprint(folder: &Path, machine: &str) -> Result<(String, Package), Problem> {
    let root = normal(folder)?;
    let tree = walk(&root)?;
    let (manifest, manifest_bytes) = manifest_of(&tree)?;
    let package = check(&root, name_of(&root), &tree, manifest)?;
    let mut digest = Sha256::new();
    for field in ["clipmonger-plugin-v1", machine, &package.manifest.id] {
        digest.update(field.as_bytes());
        digest.update([0]);
    }
    let mut left = MAX_BYTES;
    for file in &tree.files {
        let read_now;
        let content = if file.name == manifest::FILE {
            &manifest_bytes
        } else {
            read_now = read(&file.path, left)?;
            &read_now
        };
        // A file may have grown since the walk.
        left = left
            .checked_sub(content.len() as u64)
            .ok_or(Problem::TooLarge)?;
        digest.update(file.name.as_bytes());
        digest.update([0]);
        digest.update((content.len() as u64).to_le_bytes());
        digest.update(content);
    }
    let hex = digest
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
    Ok((hex, package))
}

/// What the file system says about each file, to notice a change without
/// reading any of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot(Vec<Stat>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stat {
    name: String,
    size: u64,
    modified: Option<SystemTime>,
    /// Change time and inode, which a program cannot set back.
    #[cfg(unix)]
    changed: (i64, i64, u64),
}

/// The state of the files in `folder`.
///
/// # Errors
///
/// Returns why the folder can no longer be walked.
pub fn snapshot(folder: &Path) -> Result<Snapshot, Problem> {
    let tree = walk(&normal(folder)?)?;
    let stats = tree.files.into_iter().map(|file| {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Stat {
            size: file.meta.len(),
            modified: file.meta.modified().ok(),
            #[cfg(unix)]
            changed: (file.meta.ctime(), file.meta.ctime_nsec(), file.meta.ino()),
            name: file.name,
        }
    });
    Ok(Snapshot(stats.collect()))
}

/// The names in `plugins_dir` that stand for a plugin: folders and links, so
/// that a link is listed as refused rather than passed over.
#[must_use]
pub fn discover(plugins_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .is_ok_and(|kind| kind.is_dir() || kind.is_symlink())
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort_unstable();
    names.truncate(MAX_LISTED);
    names
}

/// A hidden name in `plugins_dir` that nothing else has.
fn hidden(plugins_dir: &Path, prefix: &str) -> io::Result<PathBuf> {
    let random = crate::entropy::random_u64().map_err(io::Error::other)?;
    Ok(plugins_dir.join(format!("{prefix}{random:016x}")))
}

fn create_folder(path: &Path) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn copy(tree: &Tree, to: &Path) -> Result<(), InstallError> {
    for name in &tree.folders {
        create_folder(&to.join(name))?;
    }
    let mut left = MAX_BYTES;
    for file in &tree.files {
        let content = read(&file.path, left)?;
        left -= content.len() as u64;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(
            &mut options,
            if executable(&file.meta) { 0o700 } else { 0o600 },
        );
        options.open(to.join(&file.name))?.write_all(&content)?;
    }
    Ok(())
}

/// Removes what an install that did not finish has copied.
struct Incoming(PathBuf);

impl Drop for Incoming {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Copy the plugin in `source` into `plugins_dir` under its id and return the
/// id. The copy is checked before it takes that name, and an installed plugin
/// of the id is replaced only with `replace`.
///
/// # Errors
///
/// Nothing is installed and an installed plugin stays when the id is taken,
/// `source` is not a plugin, or the copy fails. A `source` in `plugins_dir`
/// is an [`io::ErrorKind::InvalidInput`] error.
pub fn install(source: &Path, plugins_dir: &Path, replace: bool) -> Result<String, InstallError> {
    let source = normal(source)?;
    let meta = fs::symlink_metadata(&source).map_err(|_| Problem::Unreadable)?;
    if meta.is_symlink() {
        return Err(Problem::Link.into());
    }
    let real = fs::canonicalize(&source).map_err(|_| Problem::Unreadable)?;
    // By identity, so that another spelling of the path changes nothing.
    if real
        .ancestors()
        .any(|above| same_file::is_same_file(above, plugins_dir).unwrap_or(false))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the folder is inside the plugins folder",
        )
        .into());
    }
    let tree = walk(&source)?;
    let id = manifest_of(&tree)?.0.id;

    fs::create_dir_all(plugins_dir)?;
    let incoming = Incoming(hidden(plugins_dir, ".incoming-")?);
    create_folder(&incoming.0)?;
    copy(&tree, &incoming.0)?;
    // The source may have changed since its manifest was read.
    inspect_as(&incoming.0, &id)?;

    let target = plugins_dir.join(&id);
    match fs::symlink_metadata(&target) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::rename(&incoming.0, &target)?;
        }
        Err(error) => return Err(error.into()),
        Ok(_) if !replace => return Err(InstallError::Exists),
        Ok(_) => {
            let old = hidden(plugins_dir, ".old-")?;
            fs::rename(&target, &old)?;
            if let Err(error) = fs::rename(&incoming.0, &target) {
                fs::rename(&old, &target)?;
                return Err(error.into());
            }
            // The new plugin is in place; a leftover is not listed.
            let _ = delete(&old);
        }
    }
    Ok(id)
}

/// Delete what is at `path`. A link goes, what it points to stays.
fn delete(path: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        fs::remove_dir_all(path)
    } else {
        // Windows removes a link to a folder as a folder.
        #[cfg(windows)]
        if kind.is_symlink() && fs::remove_dir(path).is_ok() {
            return Ok(());
        }
        fs::remove_file(path)
    }
}

/// Delete the folder `id` in `plugins_dir`, one that [`discover`] lists. It
/// need not be the id of a plugin.
///
/// # Errors
///
/// Returns why nothing was, or only part was, deleted: there is no such name
/// in the list, or the file system refused.
pub fn remove(plugins_dir: &Path, id: &str) -> io::Result<()> {
    if !valid_id(id) && !discover(plugins_dir).iter().any(|name| name == id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a plugin id",
        ));
    }
    delete(&plugins_dir.join(id))
}
