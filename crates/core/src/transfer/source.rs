//! Reading a file to import, one item at a time and never more than a cap.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use zip::ZipArchive;

use super::archive::{
    FORMAT_NAME, FORMAT_VERSION, HISTORY_ENTRY, MANIFEST_ENTRY, PERMANENTS_ENTRY, SETTINGS_ENTRY,
};
use super::arsclip;
use super::record::{
    note_unknown, DecodeError, Decoded, Record, MAX_LINE_BYTES, MAX_SETTINGS_BYTES, MAX_TOTAL_BYTES,
};
use super::TransferError;
use crate::store::check_zip_entry;
use crate::CoreError;

/// SHA-256 of what one item was read from.
pub type ItemDigest = [u8; 32];

/// One thing a source holds.
#[derive(Debug)]
pub enum Item {
    Record(Box<Decoded>),
    /// Something that could not be taken as a record.
    Refused(DecodeError),
    /// The settings file's text.
    Settings(String),
    /// Names, cleaned and shortened, of ignored fields that belong to no
    /// record.
    UnknownFields(Vec<String>),
    /// Something to tell the user about the source. It holds no clip content.
    Message(String),
    /// So many records of a kind this version does not know.
    UnknownRecords(u64),
    /// Nothing: a place where the import can be cancelled. Its digest does
    /// not count.
    Blank,
}

/// What an import reads from. It is read more than once: every read must give
/// the same items in the same order, and an item's digest must change when
/// the item does.
pub trait ImportSource {
    /// Hand every item to `each`, stopping at its first error.
    ///
    /// # Errors
    ///
    /// Whatever `each` returns, or why the source cannot be read.
    fn read(
        &self,
        each: &mut dyn FnMut(ItemDigest, Item) -> Result<(), TransferError>,
    ) -> Result<(), TransferError>;
}

/// Most entries an export ZIP may have.
const MAX_ENTRIES: usize = 8;
/// Most blank lines a file may have, all entries together. They are no
/// records, so the record cap passes them by.
const MAX_BLANK_LINES: u32 = 10_000;
/// The keys of [`super::archive::Manifest`].
const MANIFEST_KEYS: [&str; 9] = [
    "format",
    "format_version",
    "app_version",
    "created_ms",
    "history",
    "permanents",
    "groups",
    "settings",
    "sources",
];
/// Largest manifest: it names every group.
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
/// The database entries only a backup has, plain and encrypted.
const BACKUP_ENTRIES: [&str; 2] = [
    crate::store_files::PLAIN_DB,
    crate::store_files::ENCRYPTED_DB,
];
const BOM: &[u8] = b"\xef\xbb\xbf";
const DAMAGED: TransferError = TransferError::BadFile("the archive is damaged");

/// An export ZIP, a JSON Lines file or `ArsClip`'s data (its database, its
/// program folder or a ZIP of it), told apart by content.
#[derive(Debug, Clone)]
pub struct FileSource {
    path: PathBuf,
}

impl FileSource {
    #[must_use]
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }
}

impl ImportSource for FileSource {
    fn read(
        &self,
        each: &mut dyn FnMut(ItemDigest, Item) -> Result<(), TransferError>,
    ) -> Result<(), TransferError> {
        // Asked first: opening a pipe would wait for its writer.
        let metadata = std::fs::metadata(&self.path)?;
        if metadata.is_dir() {
            return arsclip::read_folder(&self.path, each);
        }
        if !metadata.is_file() {
            return Err(TransferError::NotAnExport);
        }
        let mut file = BufReader::new(File::open(&self.path)?);
        let start = file.fill_buf()?;
        if start.starts_with(arsclip::HEADER) {
            arsclip::read_file(&self.path, each)
        } else if start.starts_with(b"PK") {
            read_zip(file, &self.path, each)
        } else {
            read_lines(&mut file, MAX_TOTAL_BYTES, true, &mut 0, each)?;
            Ok(())
        }
    }
}

fn read_zip(
    file: BufReader<File>,
    path: &Path,
    each: &mut dyn FnMut(ItemDigest, Item) -> Result<(), TransferError>,
) -> Result<(), TransferError> {
    let mut zip = ZipArchive::new(file).map_err(|_| DAMAGED)?;
    if BACKUP_ENTRIES
        .iter()
        .any(|name| zip.index_for_name(name).is_some())
    {
        return Err(TransferError::IsBackup);
    }
    // Every export has a manifest; a zipped ArsClip folder has a database.
    if zip.index_for_name(MANIFEST_ENTRY).is_none() && arsclip::read_zip(&mut zip, path, each)? {
        return Ok(());
    }
    if zip.len() > MAX_ENTRIES {
        return Err(TransferError::BadFile("too many entries"));
    }
    let mut total = 0;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|_| DAMAGED)?;
        check_zip_entry(&entry, &mut total)?;
        let name = entry.name().map_err(|_| DAMAGED)?;
        let known = [
            MANIFEST_ENTRY,
            HISTORY_ENTRY,
            PERMANENTS_ENTRY,
            SETTINGS_ENTRY,
        ]
        .contains(&name.as_ref());
        if !known || entry.is_dir() {
            return Err(TransferError::BadFile("an entry no export has"));
        }
    }
    let manifest = read_text(&mut zip, MANIFEST_ENTRY, MAX_MANIFEST_BYTES)?
        .ok_or(TransferError::NotAnExport)?;
    let unknown = check_manifest(&manifest)?;
    if !unknown.is_empty() {
        let digest = Sha256::digest(unknown.join("\n").as_bytes()).into();
        each(digest, Item::UnknownFields(unknown))?;
    }
    let mut unpacked = manifest.len() as u64;
    let mut blank = 0;
    // Permanent clips first, as they are written.
    for name in [PERMANENTS_ENTRY, HISTORY_ENTRY] {
        let Some(index) = zip.index_for_name(name) else {
            continue;
        };
        let entry = zip.by_index(index).map_err(|_| DAMAGED)?;
        // The declared size was checked above; hold the content to it.
        let declared = entry.size();
        let left = MAX_TOTAL_BYTES.saturating_sub(unpacked);
        let mut lines = BufReader::new(entry);
        unpacked += read_lines(&mut lines, declared.min(left), false, &mut blank, each)?;
    }
    if let Some(settings) = read_text(&mut zip, SETTINGS_ENTRY, MAX_SETTINGS_BYTES)? {
        let digest = Sha256::digest(settings.as_bytes()).into();
        each(digest, Item::Settings(settings))?;
    }
    Ok(())
}

/// A whole entry of at most `cap` bytes, as UTF-8.
fn read_text(
    zip: &mut ZipArchive<BufReader<File>>,
    name: &str,
    cap: u64,
) -> Result<Option<String>, TransferError> {
    let Some(index) = zip.index_for_name(name) else {
        return Ok(None);
    };
    let entry = zip.by_index(index).map_err(|_| DAMAGED)?;
    let cap = cap.min(entry.size());
    let mut bytes = Vec::new();
    entry
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DAMAGED)?;
    if bytes.len() as u64 > cap {
        return Err(TransferError::BadFile("an entry is too large"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| TransferError::BadFile("an entry is not UTF-8"))
}

/// Whether `text` is the manifest of a readable export; the names of the keys
/// no export writes.
fn check_manifest(text: &str) -> Result<Vec<String>, TransferError> {
    let manifest: toml::Table = toml::from_str(text).map_err(|_| TransferError::NotAnExport)?;
    if manifest.get("format").and_then(toml::Value::as_str) != Some(FORMAT_NAME) {
        return Err(TransferError::NotAnExport);
    }
    let version = manifest
        .get("format_version")
        .and_then(toml::Value::as_integer);
    if version != Some(i64::from(FORMAT_VERSION)) {
        return Err(TransferError::NewerFormat);
    }
    let mut unknown = Vec::new();
    for key in manifest.keys() {
        if !MANIFEST_KEYS.contains(&key.as_str()) {
            note_unknown(&mut unknown, key);
        }
    }
    Ok(unknown)
}

/// One line read by [`next_line`].
struct Line {
    digest: ItemDigest,
    /// Longer than the cap, so not kept.
    too_long: bool,
}

/// Read up to and including the next line feed into `line`, keeping at most
/// `keep` bytes of it. `used` counts every byte read, up to `total`.
fn next_line(
    input: &mut impl BufRead,
    line: &mut Vec<u8>,
    keep: usize,
    used: &mut u64,
    total: u64,
) -> Result<Option<Line>, TransferError> {
    line.clear();
    let mut hasher = Sha256::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let buffer = input.fill_buf()?;
        if buffer.is_empty() {
            break;
        }
        any = true;
        let end = buffer.iter().position(|&byte| byte == b'\n');
        let part = &buffer[..end.unwrap_or(buffer.len())];
        let taken = part.len() + usize::from(end.is_some());
        *used += taken as u64;
        if *used > total {
            return Err(TransferError::BadFile("the file is too large"));
        }
        hasher.update(part);
        if too_long || part.len() > keep - line.len() {
            too_long = true;
            line.clear();
        } else {
            line.extend_from_slice(part);
        }
        input.consume(taken);
        if end.is_some() {
            break;
        }
    }
    Ok(any.then(|| Line {
        digest: hasher.finalize().into(),
        too_long,
    }))
}

/// Decode every line of `input`, at most `total` bytes of it, and return how
/// many bytes there were. `whole_file` is a file of its own rather than an
/// archive entry: it must start like JSON Lines. `blank` counts the blank
/// lines of the whole source.
fn read_lines(
    input: &mut impl BufRead,
    total: u64,
    whole_file: bool,
    blank: &mut u32,
    each: &mut dyn FnMut(ItemDigest, Item) -> Result<(), TransferError>,
) -> Result<u64, TransferError> {
    let mut line = Vec::new();
    let mut used = 0;
    let mut first_line = true;
    let mut first_record = whole_file;
    // Room for a byte order mark and a carriage return.
    let keep = MAX_LINE_BYTES + BOM.len() + 1;
    while let Some(read) =
        next_line(input, &mut line, keep, &mut used, total).map_err(|error| match error {
            // Reading an entry fails only when the archive is bad.
            TransferError::Core(CoreError::Io(_)) if !whole_file => DAMAGED,
            other => other,
        })?
    {
        let mut text = line.as_slice();
        if std::mem::take(&mut first_line) {
            text = text.strip_prefix(BOM).unwrap_or(text);
        }
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        if !read.too_long && text.iter().all(u8::is_ascii_whitespace) {
            *blank += 1;
            if *blank > MAX_BLANK_LINES {
                return Err(TransferError::BadFile("too many blank lines"));
            }
            // A run of them can take long, each being as long as a record.
            each(read.digest, Item::Blank)?;
            continue;
        }
        if std::mem::take(&mut first_record)
            && text.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{')
        {
            return Err(TransferError::NotAnExport);
        }
        let item = if read.too_long {
            Item::Refused(DecodeError::OverCap(super::record::Cap::Line))
        } else {
            match Record::decode(text) {
                Ok(decoded) => Item::Record(Box::new(decoded)),
                Err(DecodeError::NewerFormat) => return Err(TransferError::NewerFormat),
                Err(error) => Item::Refused(error),
            }
        };
        each(read.digest, item)?;
    }
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_within_their_caps() {
        let mut input = BufReader::with_capacity(3, &b"abcdefgh\nij\n\nklm"[..]);
        let mut line = Vec::new();
        let mut used = 0;
        let mut read = |line: &mut Vec<u8>| {
            next_line(&mut input, line, 4, &mut used, 100)
                .unwrap()
                .map(|l| (l.too_long, l.digest))
        };
        let digest = |bytes: &[u8]| -> ItemDigest { Sha256::digest(bytes).into() };
        assert_eq!(read(&mut line), Some((true, digest(b"abcdefgh"))));
        assert_eq!(line, b"");
        assert_eq!(read(&mut line), Some((false, digest(b"ij"))));
        assert_eq!(line, b"ij");
        assert_eq!(read(&mut line), Some((false, digest(b""))));
        assert_eq!(read(&mut line), Some((false, digest(b"klm"))));
        assert_eq!(read(&mut line), None);
        let mut input = BufReader::new(&b"abcdefgh"[..]);
        let error = next_line(&mut input, &mut line, 100, &mut 0, 7).map(|_| ());
        assert!(matches!(error, Err(TransferError::BadFile(_))));
    }
}
