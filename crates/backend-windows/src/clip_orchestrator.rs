//! Private clipboard swap orchestration. Native calls cannot be preempted by
//! the snapshot deadline; completed reads are rejected after the deadline.
use clipmonger_platform::types::{Error, Result};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChordAction {
    PressShift,
    ReleaseShift,
    PressCtrl,
    ClickV,
    ReleaseCtrl,
}

pub(crate) trait ChordDriver {
    fn init(&mut self) -> std::result::Result<(), String>;
    fn perform(&mut self, action: ChordAction) -> std::result::Result<(), String>;
}

pub(crate) fn run_chord<D: ChordDriver>(driver: &mut D) -> std::result::Result<(), String> {
    run_chord_with_shift(driver, false)
}

pub(crate) fn run_chord_with_shift<D: ChordDriver>(
    driver: &mut D,
    shift: bool,
) -> std::result::Result<(), String> {
    driver.init()?;
    if shift {
        driver.perform(ChordAction::PressShift)?;
    }
    let result = (|| {
        driver.perform(ChordAction::PressCtrl)?;
        let v_res = driver.perform(ChordAction::ClickV);
        let release = driver.perform(ChordAction::ReleaseCtrl);
        v_res.and(release)
    })();
    let release = if shift {
        driver.perform(ChordAction::ReleaseShift)
    } else {
        Ok(())
    };
    result.and(release)
}

#[cfg(windows)]
pub(crate) struct EnigoChordDriver {
    enigo: Option<enigo::Enigo>,
}

#[cfg(windows)]
impl EnigoChordDriver {
    pub(crate) fn new() -> Self {
        Self { enigo: None }
    }
}

#[cfg(windows)]
impl ChordDriver for EnigoChordDriver {
    fn init(&mut self) -> std::result::Result<(), String> {
        let e = enigo::Enigo::new(&enigo::Settings::default()).map_err(|e| format!("{e}"))?;
        self.enigo = Some(e);
        Ok(())
    }
    fn perform(&mut self, action: ChordAction) -> std::result::Result<(), String> {
        use enigo::Keyboard;
        let enigo = self.enigo.as_mut().ok_or("chord driver not initialized")?;
        match action {
            ChordAction::PressShift => enigo
                .key(enigo::Key::Shift, enigo::Direction::Press)
                .map_err(|e| format!("{e}")),
            ChordAction::ReleaseShift => enigo
                .key(enigo::Key::Shift, enigo::Direction::Release)
                .map_err(|e| format!("{e}")),
            ChordAction::PressCtrl => enigo
                .key(enigo::Key::Control, enigo::Direction::Press)
                .map_err(|e| format!("{e}")),
            ChordAction::ClickV => enigo
                .key(enigo::Key::V, enigo::Direction::Click)
                .map_err(|e| format!("{e}")),
            ChordAction::ReleaseCtrl => enigo
                .key(enigo::Key::Control, enigo::Direction::Release)
                .map_err(|e| format!("{e}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SnapshotKind {
    Available(Vec<(u32, Vec<u8>)>),
    VerifiedEmpty,
    Disabled,
}

#[derive(Debug)]
pub(crate) struct BeginSuccess {
    pub(crate) saved: SnapshotKind,
    pub(crate) seq: Option<String>,
    pub(crate) temp_text: Option<Vec<u8>>,
    pub(crate) saved_file_list: Option<Vec<u8>>,
}

#[derive(Debug)]
pub(crate) struct BeginError {
    pub(crate) primary: Error,
    pub(crate) rollback: Option<Error>,
    pub(crate) close: Option<Error>,
}

impl BeginError {
    // Only bounded status flags cross the diagnostic boundary, never content
    // or platform error strings supplied by clipboard owners.
    pub(crate) fn into_primary(self) -> Error {
        if self.rollback.is_some() || self.close.is_some() {
            eprintln!(
                "clipboard publication cleanup: rollback_failed={} close_failed={}",
                self.rollback.is_some(),
                self.close.is_some()
            );
        }
        self.primary
    }
}

type NativeOps = Vec<(u32, Vec<u8>)>;

pub(crate) fn prepare_ops(payloads: &[(String, Vec<u8>)]) -> Result<NativeOps> {
    use crate::transfer::imp;
    if payloads.is_empty() {
        return Err(Error::Unsupported(
            "clipboard restore needs stored payload bytes".into(),
        ));
    }
    let needs_text = payloads
        .iter()
        .any(|(mime, _)| mime == "text/plain" || mime == "text/plain;charset=utf-8");
    let text_locale = if needs_text {
        Some(crate::text_encoding::text_locale_and_pages()?)
    } else {
        None
    };
    let mut ops = Vec::with_capacity(payloads.len() * 4 + 2);
    for (mime, bytes) in payloads {
        if mime == "text/plain" || mime == "text/plain;charset=utf-8" {
            let text = std::str::from_utf8(bytes)
                .map_err(|e| Error::Internal(format!("{mime} payload is not UTF-8: {e}")))?;
            let (lcid, ansi_cp, oem_cp) = text_locale.unwrap();
            let companions = crate::text_encoding::encode_text_companions_with_locale(
                text, lcid, ansi_cp, oem_cp,
            )?;
            ops.extend(companions);
        } else {
            let id = imp::id_for_mime(mime)?;
            ops.push((id, crate::transfer::encode_native(mime, bytes)?));
            if mime == "image/png" {
                if let Ok(dib) = crate::dib::png_to_dib(bytes) {
                    ops.push((imp::CF_DIB, dib));
                }
            }
            if mime == "text/uri-list" && !payloads.iter().any(|(m, _)| m == imp::DROP_EFFECT_MIME)
            {
                ops.push((
                    imp::register(imp::DROP_EFFECT_FORMAT)?,
                    imp::DROPEFFECT_COPY.to_le_bytes().to_vec(),
                ));
            }
        }
    }
    Ok(ops)
}

pub(crate) trait ClipBackend {
    fn open(&mut self) -> Result<()>;
    fn close(&mut self) -> Result<()>;
    fn empty(&mut self) -> Result<()>;
    // Both publication and restoration receive native bytes, never MIME bytes.
    fn set(&mut self, id: u32, bytes: &[u8]) -> Result<()>;
    fn get(&mut self, id: u32, cap: u64) -> Result<Vec<u8>>;
    fn guard_text_prefix(&mut self, cap: usize) -> Result<Vec<u8>>;
    fn text_available(&mut self) -> Result<bool>;
    fn enum_formats(&mut self) -> Result<Vec<u32>>;
    fn seq(&self) -> Option<String>;
    fn size(&self, id: u32) -> Option<u64>;
    fn format_name(&self, _id: u32) -> Option<String> {
        None
    }
    fn snapshot_file_list(
        &self,
        _saved: &NativeOps,
        _cap: u64,
        _started: Instant,
        _budget: Duration,
    ) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(windows)]
pub(crate) struct WinBackend {
    owner: crate::sys::ClipboardWindow,
}

#[cfg(windows)]
impl WinBackend {
    pub(crate) fn new() -> Result<Self> {
        let owner = crate::sys::ClipboardWindow::new().ok_or_else(|| {
            Error::Unavailable(format!(
                "clipboard open: no owner window: {}",
                crate::sys::last_error()
            ))
        })?;
        Ok(Self { owner })
    }
}

#[cfg(windows)]
impl ClipBackend for WinBackend {
    fn open(&mut self) -> Result<()> {
        for attempt in 0..5 {
            match clipboard_win::raw::open_for(self.owner.hwnd()) {
                Ok(()) => return Ok(()),
                Err(e) if attempt == 4 => {
                    return Err(Error::Timeout(format!("clipboard open timed out: {e}")))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        unreachable!("bounded open retry")
    }
    fn close(&mut self) -> Result<()> {
        clipboard_win::raw::close().map_err(|e| crate::transfer::imp::clip_error("close", e))
    }
    fn empty(&mut self) -> Result<()> {
        clipboard_win::raw::empty().map_err(|e| crate::transfer::imp::clip_error("empty", e))
    }
    fn set(&mut self, id: u32, bytes: &[u8]) -> Result<()> {
        clipboard_win::raw::set_without_clear(id, bytes)
            .map_err(|e| crate::transfer::imp::clip_error("set", e))
    }
    fn get(&mut self, id: u32, cap: u64) -> Result<Vec<u8>> {
        let size = clipboard_win::raw::size(id)
            .ok_or_else(|| Error::Io("clipboard allocation size unavailable".into()))?
            .get();
        check_size(size as u64, cap)?;
        let mut bytes = vec![0; size];
        let copied = clipboard_win::raw::get(id, &mut bytes)
            .map_err(|e| crate::transfer::imp::clip_error("get", e))?;
        if copied != size
            || clipboard_win::raw::size(id).map(std::num::NonZeroUsize::get) != Some(size)
        {
            return Err(Error::Io("clipboard allocation changed during read".into()));
        }
        Ok(bytes)
    }
    fn guard_text_prefix(&mut self, cap: usize) -> Result<Vec<u8>> {
        crate::sys::with_clipboard_bytes(crate::transfer::imp::CF_UNICODETEXT, |bytes| {
            Ok(bytes[..bytes.len().min(cap)].to_vec())
        })
    }
    fn text_available(&mut self) -> Result<bool> {
        // IsClipboardFormatAvailable is a typed availability query: FALSE
        // means absent; GetClipboardData errors never stand in for absence.
        Ok(clipboard_win::raw::is_format_avail(
            crate::transfer::imp::CF_UNICODETEXT,
        ))
    }
    fn enum_formats(&mut self) -> Result<Vec<u32>> {
        crate::sys::clipboard_formats_checked()
    }
    fn seq(&self) -> Option<String> {
        clipboard_win::raw::seq_num().map(|n| n.get().to_string())
    }
    fn size(&self, id: u32) -> Option<u64> {
        clipboard_win::raw::size(id).map(|n| n.get() as u64)
    }
    fn format_name(&self, id: u32) -> Option<String> {
        crate::transfer::imp::format_name(id)
    }
    fn snapshot_file_list(
        &self,
        saved: &NativeOps,
        cap: u64,
        started: Instant,
        budget: Duration,
    ) -> Option<Vec<u8>> {
        crate::transfer::ansi_snapshot_file_list(
            saved,
            cap,
            || started.elapsed() <= budget,
            crate::transfer::imp::format_name,
            crate::transfer::imp::read_uri_list,
        )
    }
}

fn check_size(size: u64, cap: u64) -> Result<()> {
    if size > cap {
        return Err(Error::TooLarge("clipboard data exceeds cap".into()));
    }
    Ok(())
}

fn snapshot_opened<B: ClipBackend>(
    backend: &mut B,
    ids: &[u32],
    max_bytes: u64,
    budget: Duration,
    file_limit: Option<u64>,
) -> Result<(SnapshotKind, Option<Vec<u8>>)> {
    let started = Instant::now();
    let formats = backend.enum_formats()?;
    let empty = formats.is_empty();
    let mut saved = Vec::new();
    for id in formats {
        if !ids.contains(&id) {
            continue;
        }
        let size = backend
            .size(id)
            .ok_or_else(|| Error::Io("clipboard snapshot size unavailable".into()))?;
        check_size(size, max_bytes)?;
        if started.elapsed() > budget {
            return Err(Error::TooLarge("clipboard snapshot over budget".into()));
        }
        let bytes = backend.get(id, max_bytes)?;
        check_size(bytes.len() as u64, max_bytes)?;
        if started.elapsed() > budget {
            return Err(Error::TooLarge("clipboard snapshot over budget".into()));
        }
        saved.push((id, bytes));
    }
    if started.elapsed() > budget {
        return Err(Error::TooLarge("clipboard snapshot over budget".into()));
    }
    let file_list = file_limit.and_then(|limit| {
        backend.snapshot_file_list(
            &saved,
            limit.min(max_bytes.saturating_mul(5)),
            started,
            budget,
        )
    });
    if started.elapsed() > budget {
        return Err(Error::TooLarge("clipboard snapshot over budget".into()));
    }
    if empty {
        Ok((SnapshotKind::VerifiedEmpty, None))
    } else if saved.is_empty() {
        Err(Error::Unsupported(
            "clipboard has no recoverable formats".into(),
        ))
    } else {
        Ok((SnapshotKind::Available(saved), file_list))
    }
}

/// Puts `saved` back. The count is of the formats that were written, which
/// stay on the clipboard when a later one fails.
fn restore_opened<B: ClipBackend>(backend: &mut B, saved: &SnapshotKind) -> (usize, Result<()>) {
    let mut written = 0;
    let result = (|| {
        if matches!(saved, SnapshotKind::Disabled) {
            return Ok(());
        }
        backend.empty()?;
        if let SnapshotKind::Available(formats) = saved {
            for (id, bytes) in formats {
                backend.set(*id, bytes)?;
                written += 1;
            }
        }
        Ok(())
    })();
    (written, result)
}

#[cfg(test)]
fn begin_transaction<B: ClipBackend>(
    backend: &mut B,
    payloads: &[(String, Vec<u8>)],
    restore: bool,
    snapshot_ids: &[u32],
    max_bytes: u64,
    budget: Duration,
) -> std::result::Result<BeginSuccess, BeginError> {
    begin_transaction_observed(
        backend,
        payloads,
        restore,
        snapshot_ids,
        max_bytes,
        budget,
        None,
    )
}

/// The text a restore must find on the clipboard after `payloads` went there.
pub(crate) fn guard_text(payloads: &[(String, Vec<u8>)]) -> Option<Vec<u8>> {
    payloads
        .iter()
        .rev()
        .find(|(mime, _)| mime == "text/plain" || mime == "text/plain;charset=utf-8")
        .map(|(_, bytes)| bytes.clone())
}

/// What a restore would put back, taken without writing.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn snapshot_clipboard<B: ClipBackend>(
    backend: &mut B,
    ids: &[u32],
    max_bytes: u64,
    budget: Duration,
    file_limit: Option<u64>,
) -> Result<(SnapshotKind, Option<Vec<u8>>)> {
    backend.open()?;
    let saved = snapshot_opened(backend, ids, max_bytes, budget, file_limit);
    let closed = backend.close();
    let saved = saved?;
    closed?;
    Ok(saved)
}

pub(crate) fn begin_transaction_observed<B: ClipBackend>(
    backend: &mut B,
    payloads: &[(String, Vec<u8>)],
    restore: bool,
    snapshot_ids: &[u32],
    max_bytes: u64,
    budget: Duration,
    observer: Option<&dyn crate::paste::ClipboardWriteObserver>,
) -> std::result::Result<BeginSuccess, BeginError> {
    let before_open_error = |primary| BeginError {
        primary,
        rollback: None,
        close: None,
    };
    let ops = prepare_ops(payloads).map_err(before_open_error)?;
    let temp_text = guard_text(payloads);
    backend.open().map_err(before_open_error)?;
    let (saved, saved_file_list) = if restore {
        match snapshot_opened(
            backend,
            snapshot_ids,
            max_bytes,
            budget,
            observer.and_then(crate::paste::ClipboardWriteObserver::snapshot_file_limit),
        ) {
            Ok(saved) => saved,
            Err(primary) => {
                return Err(BeginError {
                    primary,
                    rollback: None,
                    close: backend.close().err(),
                })
            }
        }
    } else {
        (SnapshotKind::Disabled, None)
    };
    let id = observer.and_then(|o| o.begin(payloads));
    let mut written = 0;
    let publish = (|| {
        backend.empty()?;
        for (id, bytes) in &ops {
            backend.set(*id, bytes)?;
            written += 1;
        }
        Ok(())
    })();
    if let Err(primary) = publish {
        if let (Some(o), Some(id)) = (observer, id) {
            o.failed(id);
        }
        // Without a restore, what was written stays on the clipboard. It is
        // no copy of the user's, and only its number names it.
        if let Some(o) = observer.filter(|_| !restore && written > 0) {
            let left = &ops[..written];
            if let Some(id) = o.begin_restore(left, &|id| backend.format_name(id), None) {
                let synthesised =
                    synthesised_on_close(&left.iter().map(|op| op.0).collect::<Vec<_>>());
                o.written(id, backend.seq().and_then(|s| s.parse().ok()), synthesised);
            }
        }
        let rollback = if restore {
            restore_observed(backend, &saved, saved_file_list.as_deref(), observer).err()
        } else {
            None
        };
        return Err(BeginError {
            primary,
            rollback,
            close: backend.close().err(),
        });
    }
    let open = backend
        .seq()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n != 0);
    let synthesised = synthesised_on_close(&ops.iter().map(|op| op.0).collect::<Vec<_>>());
    // Computed, never read back after closing: a number read then could be a
    // foreign copy's.
    let seq = open.map(|n| n.wrapping_add(synthesised).to_string());
    if seq.is_none() {
        let primary = Error::Io("clipboard sequence unavailable after publish".into());
        if let (Some(o), Some(id)) = (observer, id) {
            // Without a restore the content stays, and is no copy of the
            // user's.
            if restore {
                o.failed(id);
            } else {
                o.written_unnumbered(id);
            }
        }
        let rollback = if restore {
            restore_observed(backend, &saved, saved_file_list.as_deref(), observer).err()
        } else {
            None
        };
        return Err(BeginError {
            primary,
            rollback,
            close: backend.close().err(),
        });
    }
    if let (Some(o), Some(id)) = (observer, id) {
        // Before closing: the event of this write can arrive at once.
        o.written(id, open, synthesised);
    }
    backend.close().map_err(before_open_error)?;
    Ok(BeginSuccess {
        saved,
        seq,
        temp_text,
        saved_file_list,
    })
}

/// Writes `ops` over the clipboard, which the caller holds open. `numbered`
/// gets, before anyone else can see the content, the number it has now, how
/// many closing the clipboard adds to it, and whether all of `ops` was
/// written. It is not called when a failure left nothing behind.
pub(crate) fn replace_opened<B: ClipBackend>(
    backend: &mut B,
    ops: &[(u32, Vec<u8>)],
    numbered: impl FnOnce(u32, u32, bool),
) -> Result<()> {
    backend.empty()?;
    let mut written = Vec::new();
    let result = ops.iter().try_for_each(|(id, bytes)| {
        backend.set(*id, bytes)?;
        written.push(*id);
        Ok(())
    });
    if result.is_ok() || !written.is_empty() {
        let open = backend.seq().and_then(|s| s.parse::<u32>().ok());
        if let Some(open) = open.filter(|&n| n != 0) {
            numbered(open, synthesised_on_close(&written), result.is_ok());
        }
    }
    result
}

/// How many numbers `CloseClipboard` adds after these formats were written:
/// Windows then adds the rest of each family it can convert between, one
/// number per format. No other program can get one of them, as the clipboard
/// is ours until it is closed.
fn synthesised_on_close(written: &[u32]) -> u32 {
    const TEXT: [u32; 4] = [1, 7, 13, 16]; // TEXT, OEMTEXT, UNICODETEXT, LOCALE
    const BITMAP: [u32; 3] = [2, 8, 17]; // BITMAP, DIB, DIBV5
    let mut added = 0;
    // A locale alone brings no text.
    for (sources, family) in [(&TEXT[..3], &TEXT[..]), (&BITMAP[..], &BITMAP[..])] {
        if sources.iter().any(|id| written.contains(id)) {
            added += family
                .iter()
                .filter(|id| !written.contains(id))
                .map(|_| 1)
                .sum::<u32>();
        }
    }
    added
}

/// Whether the clipboard still has the sequence number it was looked at
/// with. An unknown number never matches.
pub(crate) fn same_sequence(expected: Option<u32>, current: Option<u32>) -> bool {
    expected.is_some_and(|expected| current == Some(expected))
}

fn restore_observed<B: ClipBackend>(
    backend: &mut B,
    saved: &SnapshotKind,
    saved_file_list: Option<&[u8]>,
    observer: Option<&dyn crate::paste::ClipboardWriteObserver>,
) -> Result<()> {
    if let (Some(o), SnapshotKind::Available(formats)) = (observer, saved) {
        if !o.allows_restore(formats, &|id| backend.format_name(id), saved_file_list) {
            return Ok(());
        }
    }
    let id = match saved {
        SnapshotKind::Available(formats) => observer
            .and_then(|o| o.begin_restore(formats, &|id| backend.format_name(id), saved_file_list)),
        _ => None,
    };
    let (count, result) = restore_opened(backend, saved);
    let formats = match saved {
        SnapshotKind::Available(formats) => &formats[..count],
        _ => &[],
    };
    // What a failed restore did write can be captured like the whole of it.
    let came_back = result.is_ok() || count > 0;
    let synthesised = synthesised_on_close(&formats.iter().map(|op| op.0).collect::<Vec<_>>());
    if let (Some(o), Some(id)) = (observer, id) {
        if came_back {
            o.written(id, backend.seq().and_then(|s| s.parse().ok()), synthesised);
        } else {
            o.failed(id);
        }
    }
    if let (Ok(()), Some(o), SnapshotKind::VerifiedEmpty) = (&result, observer, saved) {
        o.emptied();
    }
    if let (true, Some(o), SnapshotKind::Available(_)) = (came_back, observer, saved) {
        let sequence = backend
            .seq()
            .and_then(|s| s.parse::<u32>().ok())
            .map(|open| open.wrapping_add(synthesised));
        o.restored(
            formats,
            &|id| backend.format_name(id),
            saved_file_list,
            sequence,
        );
    }
    result
}

fn decode_text(bytes: &[u8], max_bytes: u64) -> Result<String> {
    let terminator = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .position(|pair| *pair == [0, 0])
        .ok_or_else(|| Error::Io("clipboard text has no terminator within guard limit".into()))?;
    let units = bytes[..terminator * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair));
    let mut text = String::new();
    for character in char::decode_utf16(units) {
        let character =
            character.map_err(|_| Error::Io("clipboard text is not valid UTF-16".into()))?;
        if (text.len() as u64).saturating_add(character.len_utf8() as u64) > max_bytes {
            return Err(Error::TooLarge("clipboard text over cap".into()));
        }
        text.push(character);
    }
    Ok(text)
}

#[cfg(test)]
fn finish_transaction<B: ClipBackend>(
    backend: &mut B,
    saved: &SnapshotKind,
    expected_seq: Option<&str>,
    temp_text: Option<&[u8]>,
    restore: bool,
) -> bool {
    finish_transaction_observed(backend, saved, expected_seq, temp_text, restore, None, None)
}

pub(crate) fn finish_transaction_observed<B: ClipBackend>(
    backend: &mut B,
    saved: &SnapshotKind,
    expected_seq: Option<&str>,
    temp_text: Option<&[u8]>,
    restore: bool,
    observer: Option<&dyn crate::paste::ClipboardWriteObserver>,
    saved_file_list: Option<&[u8]>,
) -> bool {
    const GUARD_CAP: u64 = 4 * 1024 * 1024;
    // ASCII is twice as large in UTF-16, plus its terminating NUL.
    const NATIVE_GUARD_CAP: usize = 2 * 4 * 1024 * 1024 + 2;
    if !restore || matches!(saved, SnapshotKind::Disabled) {
        return false;
    }
    let Some(expected) = expected_seq.filter(|s| s.parse::<u32>().is_ok_and(|n| n != 0)) else {
        return false;
    };
    if backend.open().is_err() {
        return false;
    }
    let result: Result<bool> = (|| {
        if backend.seq().as_deref() != Some(expected) {
            return Ok(false);
        }
        let available = backend.text_available()?;
        let content_ok = match temp_text {
            Some(text) if available => {
                decode_text(&backend.guard_text_prefix(NATIVE_GUARD_CAP)?, GUARD_CAP)?.as_bytes()
                    == text
            }
            None => !available,
            Some(_) => false,
        };
        if !content_ok || backend.seq().as_deref() != Some(expected) {
            return Ok(false);
        }
        restore_observed(backend, saved, saved_file_list, observer)?;
        Ok(true)
    })();
    let close = backend.close();
    result.unwrap_or(false) && close.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::imp::{self, CF_UNICODETEXT};
    use std::cell::Cell;

    // Independent fault toggles belong only to this test adapter.
    #[allow(clippy::struct_excessive_bools)]
    #[derive(Default)]
    struct Backend {
        data: NativeOps,
        events: Vec<&'static str>,
        locked: bool,
        observer_lock: std::rc::Rc<Cell<bool>>,
        projected_file: Option<Vec<u8>>,
        sequence: Cell<Option<u32>>,
        fail_open: bool,
        fail_enum: bool,
        fail_get: bool,
        fail_availability: bool,
        unknown_size: bool,
        oversized_size: bool,
        oversized_read: bool,
        slow_read: bool,
        fail_sets: Vec<usize>,
        sets: usize,
        fail_empty: bool,
        fail_close: bool,
        close_bump: bool,
        /// Emptied or written since it was opened.
        dirty: bool,
        read_bump: bool,
        attempt_writer_on_read: bool,
        writer_blocked: bool,
        writer_succeeded: bool,
        caps: Vec<u64>,
        set_ids: Vec<u32>,
        expected_at_close: Option<NativeOps>,
    }

    impl Backend {
        fn original() -> Self {
            crate::text_encoding::testing::ensure_injected_api();
            Self {
                data: vec![(CF_UNICODETEXT, native("old"))],
                sequence: Cell::new(Some(1)),
                ..Self::default()
            }
        }
        fn foreign(&mut self, append: bool) {
            if self.locked {
                self.writer_blocked = true;
                return;
            }
            self.writer_succeeded = true;
            self.events.push("foreign_write");
            if append {
                self.data.push((900, b"foreign append".to_vec()));
            } else {
                self.data = vec![(CF_UNICODETEXT, native("new"))];
            }
            self.sequence
                .set(self.sequence.get().map(|s| if s == 0 { 0 } else { s + 1 }));
        }
        fn bump(&self) {
            self.sequence
                .set(self.sequence.get().map(|s| if s == 0 { 0 } else { s + 1 }));
        }
    }
    impl Backend {
        fn read_bytes(&mut self, id: u32, cap: u64, prefix: bool) -> Result<Vec<u8>> {
            assert!(self.locked);
            self.events.push("get");
            self.caps.push(cap);
            if self.attempt_writer_on_read {
                self.foreign(true);
            }
            if self.read_bump {
                self.bump();
            }
            if self.fail_get {
                return Err(Error::Io("read: localized platform failure".into()));
            }
            if self.slow_read {
                std::thread::sleep(Duration::from_millis(3));
            }
            if self.oversized_read {
                return Ok(vec![0; 65]);
            }
            let bytes = &self
                .data
                .iter()
                .find(|(key, _)| *key == id)
                .ok_or_else(|| Error::Io("missing data despite read request".into()))?
                .1;
            if prefix {
                Ok(bytes[..bytes.len().min(usize::try_from(cap).unwrap_or(usize::MAX))].to_vec())
            } else {
                check_size(bytes.len() as u64, cap)?;
                Ok(bytes.clone())
            }
        }
    }
    impl ClipBackend for Backend {
        fn open(&mut self) -> Result<()> {
            self.events.push("open");
            if self.fail_open || self.locked {
                return Err(Error::Io("open".into()));
            }
            self.locked = true;
            self.observer_lock.set(true);
            Ok(())
        }
        fn close(&mut self) -> Result<()> {
            self.events.push("close");
            assert!(self.locked);
            if let Some(expected) = &self.expected_at_close {
                assert_eq!(
                    &self.data, expected,
                    "original raw bytes must be restored before close"
                );
            }
            self.locked = false;
            self.observer_lock.set(false);
            // A writer waiting during the guard gets its opportunity if the
            // implementation releases before the destructive restore.
            if self.attempt_writer_on_read && self.events.iter().rev().nth(1) == Some(&"get") {
                self.foreign(true);
            }
            // Windows adds the formats it synthesises on closing, one number
            // each (measured on Windows 10).
            if std::mem::take(&mut self.dirty) {
                let has = |id: u32| self.data.iter().any(|(key, _)| *key == id);
                let mut added = 0;
                if has(1) || has(7) || has(13) {
                    added += [1, 7, 13, 16].into_iter().filter(|&id| !has(id)).count();
                }
                if has(2) || has(8) || has(17) {
                    added += [2, 8, 17].into_iter().filter(|&id| !has(id)).count();
                }
                for _ in 0..added {
                    self.bump();
                }
            }
            if self.close_bump {
                self.bump();
            }
            if self.fail_close {
                Err(Error::Io("close".into()))
            } else {
                Ok(())
            }
        }
        fn empty(&mut self) -> Result<()> {
            assert!(self.locked);
            self.events.push("empty");
            if self.fail_empty {
                return Err(Error::Io("empty".into()));
            }
            self.data.clear();
            self.dirty = true;
            self.bump();
            Ok(())
        }
        fn set(&mut self, id: u32, bytes: &[u8]) -> Result<()> {
            assert!(self.locked);
            self.events.push("set");
            self.set_ids.push(id);
            self.sets += 1;
            self.dirty = true;
            if self.fail_sets.contains(&self.sets) {
                return Err(Error::Io(format!("set {}", self.sets)));
            }
            if let Some((_, value)) = self.data.iter_mut().find(|(key, _)| *key == id) {
                *value = bytes.to_vec();
            } else {
                self.data.push((id, bytes.to_vec()));
            }
            self.bump();
            Ok(())
        }
        fn get(&mut self, id: u32, cap: u64) -> Result<Vec<u8>> {
            self.read_bytes(id, cap, false)
        }
        fn guard_text_prefix(&mut self, cap: usize) -> Result<Vec<u8>> {
            self.read_bytes(CF_UNICODETEXT, cap as u64, true)
        }
        fn text_available(&mut self) -> Result<bool> {
            self.events.push("available");
            if self.fail_availability {
                Err(Error::Io("availability".into()))
            } else {
                Ok(self.data.iter().any(|(id, _)| *id == CF_UNICODETEXT))
            }
        }
        fn enum_formats(&mut self) -> Result<Vec<u32>> {
            self.events.push("enum");
            if self.fail_enum {
                Err(Error::Io("enumeration".into()))
            } else {
                Ok(self.data.iter().map(|(id, _)| *id).collect())
            }
        }
        fn seq(&self) -> Option<String> {
            self.sequence.get().map(|s| s.to_string())
        }
        fn snapshot_file_list(
            &self,
            saved: &NativeOps,
            cap: u64,
            _started: Instant,
            _budget: Duration,
        ) -> Option<Vec<u8>> {
            assert!(self.locked);
            assert_eq!(saved[0].0, 15);
            assert_eq!(cap, 128);
            self.projected_file.clone()
        }
        fn size(&self, id: u32) -> Option<u64> {
            if self.unknown_size {
                None
            } else if self.oversized_size {
                Some(u64::MAX)
            } else {
                self.data
                    .iter()
                    .find(|(key, _)| *key == id)
                    .map(|(_, bytes)| bytes.len() as u64)
            }
        }
    }
    #[test]
    #[allow(clippy::too_many_lines)] // One trace follows publication, rollback, and their distinct IDs.
    fn observer_tracks_real_publication_rollback_and_guarded_restore() {
        use crate::paste::ClipboardWriteObserver;
        use std::cell::RefCell;
        struct Observer(
            RefCell<Vec<(&'static str, u64, Option<u32>)>>,
            std::rc::Rc<Cell<bool>>,
        );
        impl ClipboardWriteObserver for Observer {
            fn begin(&self, _: &[(String, Vec<u8>)]) -> Option<u64> {
                assert!(self.1.get(), "observer begin must hold clipboard");
                let mut events = self.0.borrow_mut();
                let id = 1 + events.iter().filter(|e| e.0 == "begin").count() as u64;
                events.push(("begin", id, None));
                Some(id)
            }
            fn written(&self, id: u64, seq: Option<u32>, _: u32) {
                assert!(self.1.get());
                self.0.borrow_mut().push(("written", id, seq));
            }
            fn failed(&self, id: u64) {
                assert!(self.1.get());
                self.0.borrow_mut().push(("failed", id, None));
            }
        }
        let mut backend = Backend::original();
        let observer = Observer(RefCell::new(Vec::new()), backend.observer_lock.clone());
        let swap = begin_transaction_observed(
            &mut backend,
            &payload(),
            true,
            &[13],
            64,
            Duration::from_secs(1),
            Some(&observer),
        )
        .unwrap();
        let receipt = swap.seq.clone();
        assert_eq!(
            observer.0.borrow()[1],
            (
                "written",
                1,
                receipt.as_deref().and_then(|s| s.parse().ok())
            )
        );
        assert!(finish_transaction_observed(
            &mut backend,
            &swap.saved,
            swap.seq.as_deref(),
            swap.temp_text.as_deref(),
            true,
            Some(&observer),
            swap.saved_file_list.as_deref()
        ));
        assert_eq!(
            observer.0.borrow().iter().map(|e| e.0).collect::<Vec<_>>(),
            ["begin", "written", "begin", "written"]
        );
        observer.0.borrow_mut().clear();
        let mut backend = Backend::original();
        backend.observer_lock = observer.1.clone();
        backend.fail_sets = vec![1];
        assert!(begin_transaction_observed(
            &mut backend,
            &payload(),
            true,
            &[13],
            64,
            Duration::from_secs(1),
            Some(&observer)
        )
        .is_err());
        assert_eq!(
            observer.0.borrow().iter().map(|e| e.0).collect::<Vec<_>>(),
            ["begin", "failed", "begin", "written"]
        );
        assert_eq!(backend.data, vec![(13, native("old"))]);
        assert_eq!(
            observer.0.borrow().iter().map(|e| e.1).collect::<Vec<_>>(),
            [1, 1, 2, 2]
        );
        observer.0.borrow_mut().clear();
        let mut backend = Backend::original();
        backend.observer_lock = observer.1.clone();
        backend.fail_sets = vec![1, 2];
        assert!(begin_transaction_observed(
            &mut backend,
            &payload(),
            true,
            &[13],
            64,
            Duration::from_secs(1),
            Some(&observer)
        )
        .is_err());
        assert_eq!(
            observer
                .0
                .borrow()
                .iter()
                .map(|e| (e.0, e.1))
                .collect::<Vec<_>>(),
            [("begin", 1), ("failed", 1), ("begin", 2), ("failed", 2)]
        );
        observer.0.borrow_mut().clear();
        let mut backend = Backend::original();
        backend.observer_lock = observer.1.clone();
        assert!(begin_transaction_observed(
            &mut backend,
            &[],
            true,
            &[13],
            64,
            Duration::from_secs(1),
            Some(&observer)
        )
        .is_err());
        assert!(observer.0.borrow().is_empty());
        assert!(!finish_transaction_observed(
            &mut backend,
            &SnapshotKind::VerifiedEmpty,
            None,
            None,
            true,
            Some(&observer),
            None
        ));
        assert!(observer.0.borrow().is_empty());
    }

    #[test]
    fn file_projection_is_captured_during_snapshot_and_restored_raw() {
        use crate::paste::ClipboardWriteObserver;
        struct Files(std::rc::Rc<Cell<bool>>);
        impl ClipboardWriteObserver for Files {
            fn begin(&self, _: &[(String, Vec<u8>)]) -> Option<u64> {
                Some(1)
            }
            fn written(&self, _: u64, _: Option<u32>, _: u32) {
                assert!(self.0.get());
            }
            fn failed(&self, _: u64) {
                panic!("unexpected failure");
            }
            fn snapshot_file_limit(&self) -> Option<u64> {
                Some(128)
            }
            fn begin_restore(
                &self,
                saved: &[(u32, Vec<u8>)],
                _: &dyn Fn(u32) -> Option<String>,
                file: Option<&[u8]>,
            ) -> Option<u64> {
                assert!(self.0.get());
                assert_eq!(saved, &[(15, vec![1, 2, 3])]);
                assert_eq!(file, Some(&b"file:///C:/a"[..]));
                Some(2)
            }
        }
        let mut backend = Backend::original();
        backend.data = vec![(15, vec![1, 2, 3])];
        backend.projected_file = Some(b"file:///C:/a".to_vec());
        let observer = Files(backend.observer_lock.clone());
        let swap = begin_transaction_observed(
            &mut backend,
            &payload(),
            true,
            &[15],
            128,
            Duration::from_secs(1),
            Some(&observer),
        )
        .unwrap();
        assert!(finish_transaction_observed(
            &mut backend,
            &swap.saved,
            swap.seq.as_deref(),
            swap.temp_text.as_deref(),
            true,
            Some(&observer),
            swap.saved_file_list.as_deref()
        ));
        assert_eq!(backend.data, vec![(15, vec![1, 2, 3])]);
    }

    fn native(text: &str) -> Vec<u8> {
        crate::transfer::encode_native("text/plain", text.as_bytes()).unwrap()
    }
    fn payload() -> Vec<(String, Vec<u8>)> {
        vec![("text/plain".into(), b"new".to_vec())]
    }
    fn begin(backend: &mut Backend) -> std::result::Result<BeginSuccess, BeginError> {
        begin_transaction(
            backend,
            &payload(),
            true,
            &[CF_UNICODETEXT],
            64,
            Duration::from_secs(1),
        )
    }
    fn finish(backend: &mut Backend, swap: &BeginSuccess) -> bool {
        finish_transaction(
            backend,
            &swap.saved,
            swap.seq.as_deref(),
            swap.temp_text.as_deref(),
            true,
        )
    }

    fn assert_decoded_guard(text: &str, should_restore: bool) {
        let mut backend = Backend::original();
        backend.data = vec![(CF_UNICODETEXT, native(text))];
        let saved = SnapshotKind::Available(vec![(CF_UNICODETEXT, native("old"))]);
        assert_eq!(
            finish_transaction_observed(
                &mut backend,
                &saved,
                Some("1"),
                Some(text.as_bytes()),
                true,
                None,
                None,
            ),
            should_restore
        );
        assert_eq!(
            backend.data[0].1,
            native(if should_restore { "old" } else { text })
        );
    }

    #[test]
    fn decoded_guard_restores_three_mib_ascii() {
        assert_decoded_guard(&"a".repeat(3 * 1024 * 1024), true);
    }

    #[test]
    fn decoded_guard_accepts_four_mib_ascii_and_rejects_above() {
        assert_decoded_guard(&"a".repeat(4 * 1024 * 1024), true);
        assert_decoded_guard(&"a".repeat(4 * 1024 * 1024 + 1), false);
    }

    #[test]
    fn decoded_guard_rejects_utf8_expansion_over_limit() {
        assert_decoded_guard(&"€".repeat((4 * 1024 * 1024 / 3) + 1), false);
    }

    fn finish_native_guard(raw: Vec<u8>, text: &str) -> bool {
        let mut backend = Backend::original();
        backend.data = vec![(CF_UNICODETEXT, raw)];
        finish_transaction_observed(
            &mut backend,
            &SnapshotKind::Available(vec![(CF_UNICODETEXT, native("old"))]),
            Some("1"),
            Some(text.as_bytes()),
            true,
            None,
            None,
        )
    }

    #[test]
    fn decoded_guard_accepts_terminated_exact_limit_with_odd_allocation_padding() {
        let text = "a".repeat(4 * 1024 * 1024);
        let mut raw = native(&text);
        raw.extend([0x7f, 0x42, 0x31]);
        assert!(finish_native_guard(raw, &text));
    }

    #[test]
    fn decoded_guard_rejects_unterminated_or_truncated_content() {
        let text = "short";
        let mut raw = native(text);
        raw.truncate(raw.len() - 2);
        assert!(!finish_native_guard(raw, text));
        let long = "a".repeat(4 * 1024 * 1024 + 1);
        let mut raw = native(&long);
        raw.extend([1, 2, 3]);
        assert!(!finish_native_guard(raw, &long));
    }

    struct Chord {
        events: Vec<ChordAction>,
        fail: Option<ChordAction>,
        init_error: bool,
        release_error: bool,
    }
    impl ChordDriver for Chord {
        fn init(&mut self) -> std::result::Result<(), String> {
            if self.init_error {
                Err("init".into())
            } else {
                Ok(())
            }
        }
        fn perform(&mut self, action: ChordAction) -> std::result::Result<(), String> {
            self.events.push(action.clone());
            if self.fail.as_ref() == Some(&action)
                || (self.release_error && action == ChordAction::ReleaseCtrl)
            {
                Err(format!("{action:?}"))
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn c1_chord_release_order_and_primary_error() {
        for fail in [
            None,
            Some(ChordAction::PressCtrl),
            Some(ChordAction::ClickV),
            Some(ChordAction::ReleaseCtrl),
        ] {
            let mut chord = Chord {
                events: vec![],
                fail: fail.clone(),
                init_error: false,
                release_error: true,
            };
            let error = run_chord(&mut chord).unwrap_err();
            if fail == Some(ChordAction::PressCtrl) {
                assert_eq!(chord.events, [ChordAction::PressCtrl]);
                assert_eq!(error, "PressCtrl");
            } else {
                assert_eq!(
                    chord.events,
                    [
                        ChordAction::PressCtrl,
                        ChordAction::ClickV,
                        ChordAction::ReleaseCtrl
                    ]
                );
                assert_eq!(
                    error,
                    if fail == Some(ChordAction::ClickV) {
                        "ClickV"
                    } else {
                        "ReleaseCtrl"
                    }
                );
            }
        }
        let mut chord = Chord {
            events: vec![],
            fail: None,
            init_error: false,
            release_error: false,
        };
        assert!(run_chord(&mut chord).is_ok());
        chord.events.clear();
        chord.init_error = true;
        assert_eq!(run_chord(&mut chord).unwrap_err(), "init");
        assert_eq!(chord.events, []);
    }
    #[test]
    fn c3_first_and_later_publication_errors_restore_before_only_close() {
        for failure in [1, 2, 3, 4, 5] {
            let mut backend = Backend::original();
            backend.data = vec![
                (13, vec![65, 0, 0, 0, 99, 0]),
                (16, vec![0x09, 4, 0, 0]),
                (1, vec![0xe9, 0, 99]),
                (7, vec![0x82, 0, 88]),
            ];
            let original = backend.data.clone();
            backend.expected_at_close = Some(original.clone());
            backend.fail_sets = vec![failure];
            let payloads = vec![
                ("text/plain".into(), b"new".to_vec()),
                ("x-os/extra".into(), vec![1]),
            ];
            let error = begin_transaction(
                &mut backend,
                &payloads,
                true,
                &[13, 16, 1, 7],
                64,
                Duration::from_secs(1),
            )
            .unwrap_err();
            assert_eq!(error.primary.to_string(), format!("io: set {failure}"));
            assert!(error.rollback.is_none());
            assert!(error.close.is_none());
            assert_eq!(backend.data, original);
            let emitted = [13, 16, 1, 7, imp::id_for_mime("x-os/extra").unwrap()];
            assert_eq!(&backend.set_ids[..failure], &emitted[..failure]);
            assert_eq!(&backend.set_ids[failure..], &[13, 16, 1, 7]);
            assert_eq!(backend.events.iter().filter(|e| **e == "open").count(), 1);
            assert_eq!(backend.events.iter().filter(|e| **e == "close").count(), 1);
            assert_eq!(backend.events.last(), Some(&"close"));
        }
    }
    #[test]
    fn c4_snapshot_uncertainty_never_empties() {
        for fault in 0..8 {
            let mut backend = Backend::original();
            match fault {
                0 => backend.fail_enum = true,
                1 => backend.fail_get = true,
                2 => backend.unknown_size = true,
                3 => backend.oversized_size = true,
                4 => backend.oversized_read = true,
                5 => backend.slow_read = true,
                6 => backend.data = vec![(999, vec![1])],
                7 => backend.fail_open = true,
                _ => unreachable!(),
            }
            let original = backend.data.clone();
            let budget = if fault == 5 {
                Duration::from_millis(1)
            } else {
                Duration::from_secs(1)
            };
            assert!(begin_transaction(
                &mut backend,
                &payload(),
                true,
                &[CF_UNICODETEXT],
                64,
                budget
            )
            .is_err());
            assert_eq!(backend.data, original);
            assert!(!backend.events.contains(&"empty"));
        }
    }
    #[test]
    fn c4_validation_and_disabled_restore_and_verified_empty() {
        for payloads in [
            vec![],
            vec![("text/plain".into(), vec![255])],
            vec![("text/html".into(), vec![255])],
            vec![("text/uri-list".into(), b"https://example.com".to_vec())],
        ] {
            let mut backend = Backend::original();
            assert!(
                begin_transaction(&mut backend, &payloads, true, &[], 64, Duration::ZERO).is_err()
            );
            assert_eq!(backend.events, [] as [&str; 0]);
        }
        let mut backend = Backend::original();
        backend.fail_enum = true;
        backend.fail_sets = vec![1];
        assert!(
            begin_transaction(&mut backend, &payload(), false, &[], 0, Duration::ZERO).is_err()
        );
        assert!(!backend.events.contains(&"enum"));
        assert_eq!(backend.events.iter().filter(|e| **e == "empty").count(), 1);
        let mut backend = Backend::original();
        backend.data.clear();
        let swap = begin(&mut backend).unwrap();
        assert_eq!(swap.saved, SnapshotKind::VerifiedEmpty);
        assert!(finish(&mut backend, &swap));
        assert_eq!(backend.data, []);
        backend.events.clear();
        assert!(!finish_transaction(
            &mut backend,
            &SnapshotKind::Disabled,
            swap.seq.as_deref(),
            swap.temp_text.as_deref(),
            true
        ));
        assert_eq!(backend.events, [] as [&str; 0]);
    }
    #[test]
    fn c4_primary_rollback_close_fail_independently() {
        for rollback_fail in [false, true] {
            for close_fail in [false, true] {
                let mut backend = Backend::original();
                backend.fail_sets = if rollback_fail { vec![1, 2] } else { vec![1] };
                backend.fail_close = close_fail;
                let error = begin(&mut backend).unwrap_err();
                assert_eq!(error.rollback.is_some(), rollback_fail);
                assert_eq!(error.close.is_some(), close_fail);
                assert_eq!(error.into_primary().to_string(), "io: set 1");
                assert_eq!(backend.events.last(), Some(&"close"));
            }
        }
        let mut backend = Backend::original();
        backend.fail_close = true;
        assert_eq!(
            begin(&mut backend).unwrap_err().into_primary().to_string(),
            "io: close"
        );
        assert_eq!(backend.events.iter().filter(|e| **e == "empty").count(), 1);
        let mut backend = Backend::original();
        backend.fail_empty = true;
        let error = begin(&mut backend).unwrap_err();
        assert!(error.rollback.is_some());
    }
    #[test]
    fn c4_missing_publish_receipt_rolls_back_without_fresh_adoption() {
        for sequence in [None, Some(0)] {
            let mut backend = Backend::original();
            let original = backend.data.clone();
            backend.sequence.set(sequence);
            let error = begin(&mut backend).unwrap_err();
            assert!(error.primary.to_string().contains("sequence unavailable"));
            assert_eq!(backend.data, original);
            assert_eq!(backend.events.last(), Some(&"close"));
        }
    }
    /// Without a restore the content stays, and its echo must not be taken
    /// for a copy of the user's.
    #[test]
    fn a_write_left_without_a_number_stays_expected() {
        #[derive(Default)]
        struct Told {
            kept: Cell<u32>,
            failed: Cell<u32>,
        }
        impl crate::paste::ClipboardWriteObserver for Told {
            fn begin(&self, _: &[(String, Vec<u8>)]) -> Option<u64> {
                Some(1)
            }
            fn written(&self, _: u64, _: Option<u32>, _: u32) {}
            fn written_unnumbered(&self, _: u64) {
                self.kept.set(self.kept.get() + 1);
            }
            fn failed(&self, _: u64) {
                self.failed.set(self.failed.get() + 1);
            }
            fn begin_restore(
                &self,
                _: &[(u32, Vec<u8>)],
                _: &dyn Fn(u32) -> Option<String>,
                _: Option<&[u8]>,
            ) -> Option<u64> {
                Some(2)
            }
        }
        for restore in [false, true] {
            let mut backend = Backend::original();
            backend.sequence.set(None);
            let told = Told::default();
            let Err(error) = begin_transaction_observed(
                &mut backend,
                &payload(),
                restore,
                &[CF_UNICODETEXT],
                64,
                Duration::from_secs(1),
                Some(&told),
            ) else {
                panic!("no number");
            };
            assert!(error.primary.to_string().contains("sequence unavailable"));
            let expected = if restore { (0, 1) } else { (1, 0) };
            assert_eq!((told.kept.get(), told.failed.get()), expected, "{restore}");
        }
    }
    #[test]
    fn c5_same_text_republish_and_no_empty_append_win() {
        for append in [false, true] {
            let mut backend = Backend::original();
            let swap = begin(&mut backend).unwrap();
            backend.foreign(append);
            let foreign = backend.data.clone();
            backend.events.clear();
            assert!(!finish(&mut backend, &swap));
            assert_eq!(backend.data, foreign);
            assert!(!backend.events.contains(&"empty"));
        }
    }
    #[test]
    fn only_a_known_equal_sequence_number_matches() {
        assert!(same_sequence(Some(7), Some(7)));
        assert!(!same_sequence(Some(7), Some(8)));
        assert!(!same_sequence(Some(7), None));
        assert!(!same_sequence(None, None));
        assert!(!same_sequence(None, Some(7)));
    }

    #[test]
    fn the_observer_is_told_of_a_restore_only_once_it_was_written() {
        use std::cell::RefCell;
        struct Restores(RefCell<Vec<Option<u32>>>, std::rc::Rc<Cell<bool>>);
        impl crate::paste::ClipboardWriteObserver for Restores {
            fn begin(&self, _: &[(String, Vec<u8>)]) -> Option<u64> {
                Some(1)
            }
            fn written(&self, _: u64, _: Option<u32>, _: u32) {}
            fn failed(&self, _: u64) {}
            fn restored(
                &self,
                _: &[(u32, Vec<u8>)],
                _: &dyn Fn(u32) -> Option<String>,
                _: Option<&[u8]>,
                sequence: Option<u32>,
            ) {
                assert!(self.1.get(), "the clipboard is still open");
                self.0.borrow_mut().push(sequence);
            }
        }
        for fault in [None, Some("empty"), Some("set")] {
            let mut backend = Backend::original();
            let observer = Restores(RefCell::default(), backend.observer_lock.clone());
            let swap = begin_transaction_observed(
                &mut backend,
                &payload(),
                true,
                &[CF_UNICODETEXT],
                128,
                Duration::from_secs(1),
                Some(&observer),
            )
            .unwrap();
            backend.fail_empty = fault == Some("empty");
            if fault == Some("set") {
                backend.fail_sets = vec![backend.sets + 1];
            }
            let done = finish_transaction_observed(
                &mut backend,
                &swap.saved,
                swap.seq.as_deref(),
                swap.temp_text.as_deref(),
                true,
                Some(&observer),
                None,
            );
            assert_eq!(done, fault.is_none(), "{fault:?}");
            let told = if done {
                vec![backend.sequence.get()]
            } else {
                Vec::new()
            };
            assert_eq!(*observer.0.borrow(), told, "{fault:?}");
        }
    }

    #[test]
    fn the_observer_is_told_of_a_clipboard_left_empty() {
        struct Emptied(Cell<u32>, std::rc::Rc<Cell<bool>>);
        impl crate::paste::ClipboardWriteObserver for Emptied {
            fn begin(&self, _: &[(String, Vec<u8>)]) -> Option<u64> {
                Some(1)
            }
            fn written(&self, _: u64, _: Option<u32>, _: u32) {}
            fn failed(&self, _: u64) {}
            fn emptied(&self) {
                assert!(self.1.get(), "the clipboard is still open");
                self.0.set(self.0.get() + 1);
            }
        }
        let run = |backend: &mut Backend, observer: &Emptied| {
            begin_transaction_observed(
                backend,
                &payload(),
                true,
                &[CF_UNICODETEXT],
                128,
                Duration::from_secs(1),
                Some(observer),
            )
        };
        // A restore after the paste, and one that could not empty.
        for fail_empty in [false, true] {
            let mut backend = Backend::original();
            backend.data.clear();
            let observer = Emptied(Cell::new(0), backend.observer_lock.clone());
            let swap = run(&mut backend, &observer).unwrap();
            assert_eq!(observer.0.get(), 0);
            backend.fail_empty = fail_empty;
            let done = finish_transaction_observed(
                &mut backend,
                &swap.saved,
                swap.seq.as_deref(),
                swap.temp_text.as_deref(),
                true,
                Some(&observer),
                None,
            );
            assert_eq!(done, !fail_empty);
            assert_eq!(observer.0.get(), u32::from(!fail_empty), "{fail_empty}");
        }
        // The rollback of a publication that failed.
        let mut backend = Backend::original();
        backend.data.clear();
        backend.fail_sets = vec![1];
        let observer = Emptied(Cell::new(0), backend.observer_lock.clone());
        assert!(run(&mut backend, &observer).is_err());
        assert_eq!(observer.0.get(), 1);
    }

    /// The numbers each write was registered with, and the one the last
    /// restore was reported under.
    #[derive(Default)]
    struct Numbers {
        written: std::cell::RefCell<Vec<(u32, u32)>>,
        restored: Cell<Option<u32>>,
        failed: Cell<u32>,
    }
    impl crate::paste::ClipboardWriteObserver for Numbers {
        fn begin(&self, _: &[(String, Vec<u8>)]) -> Option<u64> {
            Some(1)
        }
        fn written(&self, _: u64, sequence: Option<u32>, synthesised: u32) {
            self.written
                .borrow_mut()
                .push((sequence.unwrap(), synthesised));
        }
        fn failed(&self, _: u64) {
            self.failed.set(self.failed.get() + 1);
        }
        fn begin_restore(
            &self,
            _: &[(u32, Vec<u8>)],
            _: &dyn Fn(u32) -> Option<String>,
            _: Option<&[u8]>,
        ) -> Option<u64> {
            Some(2)
        }
        fn restored(
            &self,
            _: &[(u32, Vec<u8>)],
            _: &dyn Fn(u32) -> Option<String>,
            _: Option<&[u8]>,
            sequence: Option<u32>,
        ) {
            self.restored.set(sequence);
        }
    }

    fn picture() -> Vec<(String, Vec<u8>)> {
        let mut dib = vec![0; 44];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 32;
        let png = crate::dib::dib_to_png(&dib).unwrap();
        vec![("image/png".into(), png)]
    }

    /// The last registered numbers must be exactly the one while written up to
    /// the one after closing, which no later copy can have.
    fn assert_numbers(backend: &mut Backend, numbers: &Numbers, label: &str) -> u32 {
        let (first, synthesised) = *numbers.written.borrow().last().unwrap();
        let closed = backend.sequence.get().unwrap();
        assert_eq!(numbers.failed.get(), 0, "{label}");
        assert_eq!(first + synthesised, closed, "{label}");
        backend.foreign(true);
        assert!(backend.sequence.get().unwrap() > first + synthesised);
        closed
    }

    #[test]
    fn a_write_is_registered_up_to_its_number_after_closing() {
        let html = imp::register("HTML Format").unwrap();
        let text = (CF_UNICODETEXT, native("old"));
        let markup = (html, b"<b>old</b>".to_vec());
        let bitmap = (imp::CF_DIB, vec![0; 44]);
        for (label, original) in [
            ("text and HTML", vec![text.clone(), markup.clone()]),
            ("text", vec![text.clone()]),
            ("picture", vec![bitmap.clone()]),
            ("text and picture", vec![text.clone(), bitmap]),
            ("HTML", vec![markup]),
        ] {
            for pasted in [payload(), picture()] {
                let mut backend = Backend::original();
                backend.data = original.clone();
                let numbers = Numbers::default();
                let swap = begin_transaction_observed(
                    &mut backend,
                    &pasted,
                    true,
                    &[CF_UNICODETEXT, imp::CF_DIB, html],
                    128,
                    Duration::from_secs(1),
                    Some(&numbers),
                )
                .unwrap();
                let (first, synthesised) = numbers.written.borrow()[0];
                let closed = backend.sequence.get().unwrap();
                assert_eq!(first + synthesised, closed, "{label}: paste");
                assert_eq!(swap.seq, Some(closed.to_string()), "{label}: paste");
                assert!(
                    finish_transaction_observed(
                        &mut backend,
                        &swap.saved,
                        swap.seq.as_deref(),
                        swap.temp_text.as_deref(),
                        true,
                        Some(&numbers),
                        None,
                    ),
                    "{label}: {} is put back",
                    pasted[0].0
                );
                assert_eq!(backend.data, original, "{label}");
                let closed = assert_numbers(&mut backend, &numbers, label);
                assert_eq!(numbers.restored.get(), Some(closed), "{label}");
            }
        }
    }

    /// What a failed restore did write can be captured, so it stays expected.
    #[test]
    fn a_partial_restore_is_still_expected() {
        let html = imp::register("HTML Format").unwrap();
        // How many formats the restore writes; `None` fails at emptying.
        for written in [None, Some(0), Some(1)] {
            let mut backend = Backend::original();
            backend.data.push((html, b"<b>old</b>".to_vec()));
            let numbers = Numbers::default();
            let swap = begin_transaction_observed(
                &mut backend,
                &payload(),
                true,
                &[CF_UNICODETEXT, html],
                128,
                Duration::from_secs(1),
                Some(&numbers),
            )
            .unwrap();
            match written {
                None => backend.fail_empty = true,
                Some(count) => backend.fail_sets = vec![backend.sets + count + 1],
            }
            assert!(!finish_transaction_observed(
                &mut backend,
                &swap.saved,
                swap.seq.as_deref(),
                swap.temp_text.as_deref(),
                true,
                Some(&numbers),
                None,
            ));
            if written == Some(1) {
                let closed = assert_numbers(&mut backend, &numbers, "partial");
                assert_eq!(numbers.restored.get(), Some(closed));
            } else {
                assert_eq!(numbers.failed.get(), 1, "{written:?}");
                assert_eq!(numbers.written.borrow().len(), 1, "{written:?}");
                assert_eq!(numbers.restored.get(), None, "{written:?}");
            }
        }
    }

    /// The write that puts the next clip there after a removal.
    #[test]
    fn a_replacement_is_numbered_as_it_will_be_after_closing() {
        for pasted in [payload(), picture()] {
            let mut backend = Backend::original();
            let ops = crate::transfer::write_ops(&pasted).unwrap();
            let mut registry = clipmonger_platform::paste_policy::SuppressionRegistry::new();
            let id = registry.register_pending("hash".into(), 0);
            let mut token = None;
            backend.open().unwrap();
            replace_opened(&mut backend, &ops, |open, synthesised, _| {
                registry.finalize_pending_span(id, open, synthesised);
                token = Some(open.wrapping_add(synthesised));
            })
            .unwrap();
            backend.close().unwrap();
            assert_eq!(token, backend.sequence.get(), "{}", pasted[0].0);
            let event = token.map(|number| number.to_string());
            assert!(registry.should_suppress("hash", event.as_deref(), 1));
        }
    }

    /// With restore off, what a failed publish did write stays on the
    /// clipboard: it must not be captured as a copy.
    #[test]
    fn a_partial_publish_without_restore_is_expected() {
        // The set that fails; at the first one nothing was written.
        for failing in [1, 2] {
            let mut backend = Backend::original();
            backend.fail_sets = vec![failing];
            let numbers = Numbers::default();
            begin_transaction_observed(
                &mut backend,
                &payload(),
                false,
                &[],
                128,
                Duration::from_secs(1),
                Some(&numbers),
            )
            .unwrap_err();
            assert_eq!(numbers.failed.get(), 1, "{failing}");
            assert_eq!(numbers.restored.get(), None, "nothing was restored");
            let written = numbers.written.borrow();
            if failing == 1 {
                assert!(written.is_empty(), "{written:?}");
            } else {
                assert_eq!(written.len(), 1, "what was written is expected");
                let (first, synthesised) = written[0];
                assert_eq!(Some(first + synthesised), backend.sequence.get());
            }
        }
    }

    #[test]
    fn a_partial_replacement_is_numbered_as_partial() {
        for failing in [1, 2] {
            let mut backend = Backend::original();
            backend.fail_sets = vec![failing];
            // A picture goes out as two formats.
            let ops = crate::transfer::write_ops(&picture()).unwrap();
            let mut told = None;
            backend.open().unwrap();
            replace_opened(&mut backend, &ops, |open, synthesised, whole| {
                told = Some((open.wrapping_add(synthesised), whole));
            })
            .unwrap_err();
            backend.close().unwrap();
            let expected = (failing == 2).then(|| (backend.sequence.get().unwrap(), false));
            assert_eq!(told, expected, "{failing}");
        }
    }

    #[test]
    fn a_vetoed_snapshot_is_not_put_back() {
        struct Veto;
        impl crate::paste::ClipboardWriteObserver for Veto {
            fn begin(&self, _: &[(String, Vec<u8>)]) -> Option<u64> {
                Some(1)
            }
            fn written(&self, _: u64, _: Option<u32>, _: u32) {}
            fn failed(&self, _: u64) {}
            fn allows_restore(
                &self,
                _: &[(u32, Vec<u8>)],
                _: &dyn Fn(u32) -> Option<String>,
                _: Option<&[u8]>,
            ) -> bool {
                false
            }
        }
        let mut backend = Backend::original();
        let swap = begin_transaction_observed(
            &mut backend,
            &payload(),
            true,
            &[CF_UNICODETEXT],
            128,
            Duration::from_secs(1),
            Some(&Veto),
        )
        .unwrap();
        let written = backend.data.clone();
        finish_transaction_observed(
            &mut backend,
            &swap.saved,
            swap.seq.as_deref(),
            swap.temp_text.as_deref(),
            true,
            Some(&Veto),
            None,
        );
        assert_eq!(backend.data, written);
    }

    #[test]
    fn c5_guard_writer_attempt_is_blocked_through_restore() {
        let mut backend = Backend::original();
        let original = backend.data.clone();
        let swap = begin(&mut backend).unwrap();
        backend.events.clear();
        backend.attempt_writer_on_read = true;
        assert!(finish(&mut backend, &swap));
        assert!(backend.writer_blocked);
        assert!(!backend.writer_succeeded);
        assert_eq!(backend.data, original);
        assert_eq!(
            backend.events,
            ["open", "available", "get", "empty", "set", "close"]
        );
    }
    #[test]
    fn c6_sequence_content_and_read_uncertainty_refuse() {
        for fault in 0..10 {
            let mut backend = Backend::original();
            let mut swap = begin(&mut backend).unwrap();
            match fault {
                0 => swap.seq = None,
                1 => swap.seq = Some("0".into()),
                2 => backend.sequence.set(None),
                3 => backend.sequence.set(Some(0)),
                4 => backend.close_bump = true,
                5 => backend.read_bump = true,
                6 => backend.data[0].1 = native("different"),
                7 => backend.fail_get = true,
                8 => backend.fail_availability = true,
                9 => backend.data[0].1 = vec![0; 8 * 1024 * 1024 + 4],
                _ => unreachable!(),
            }
            if fault == 4 {
                backend.bump();
            }
            let current = backend.data.clone();
            backend.events.clear();
            assert!(!finish(&mut backend, &swap), "fault {fault}");
            assert_eq!(backend.data, current);
            assert!(!backend.events.contains(&"empty"));
            assert!(backend.caps.iter().all(|cap| *cap <= 8 * 1024 * 1024 + 2));
        }
    }
    #[test]
    fn c6_close_side_sequence_change_is_never_promoted() {
        let mut backend = Backend::original();
        backend.close_bump = true;
        let swap = begin(&mut backend).unwrap();
        assert_ne!(backend.seq(), swap.seq);
        let current = backend.data.clone();
        backend.events.clear();
        assert!(!finish(&mut backend, &swap));
        assert_eq!(backend.data, current);
        assert!(!backend.events.contains(&"empty"));
    }
    #[test]
    fn c6_text_guard_decodes_native_utf16_and_refuses_malformed() {
        for invalid in [false, true] {
            let mut backend = Backend::original();
            let swap = begin(&mut backend).unwrap();
            if invalid {
                backend.data[0].1 = vec![0, 0xd8, 0, 0];
            } else {
                backend.data[0].1.extend([0, 0, 0, 0]);
            }
            assert_eq!(finish(&mut backend, &swap), !invalid);
        }
    }
    #[test]
    fn c6_nontext_typed_absence_and_read_failure_are_distinct() {
        for text_present in [false, true] {
            for read_failure in [false, true] {
                let mut backend = Backend::original();
                let swap = begin_transaction(
                    &mut backend,
                    &[("x-os/extra".into(), vec![1])],
                    true,
                    &[CF_UNICODETEXT],
                    64,
                    Duration::from_secs(1),
                )
                .unwrap();
                if text_present {
                    backend.data.push((CF_UNICODETEXT, native("foreign")));
                }
                backend.fail_get = read_failure;
                backend.events.clear();
                assert_eq!(finish(&mut backend, &swap), !text_present);
                assert!(!backend.events.contains(&"get"));
            }
        }
        let mut backend = Backend::original();
        let swap = begin(&mut backend).unwrap();
        backend.fail_get = true;
        assert!(!finish(&mut backend, &swap));
        assert!(backend.events.contains(&"get"));
    }
    #[test]
    fn c7_publication_native_framing_control() {
        let mut backend = Backend::original();
        let payloads = vec![
            ("text/html".into(), b"<b>native</b>".to_vec()),
            ("text/uri-list".into(), b"file:///C:/A.txt\r\n".to_vec()),
        ];
        begin_transaction(
            &mut backend,
            &payloads,
            true,
            &[CF_UNICODETEXT],
            1024,
            Duration::from_secs(1),
        )
        .unwrap();
        let html = backend
            .data
            .iter()
            .find(|(id, _)| *id == imp::id_for_mime("text/html").unwrap())
            .unwrap();
        assert_eq!(
            crate::html::parse_cf_html(&html.1).unwrap(),
            "<b>native</b>"
        );
        let files = backend
            .data
            .iter()
            .find(|(id, _)| *id == imp::CF_HDROP)
            .unwrap();
        assert_eq!(
            &files.1[..20],
            &[20_u32, 0, 0, 0, 1]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            &files.1[20..],
            "C:\\A.txt\0\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        );
    }
    fn one_pixel_png() -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    #[test]
    fn c7_native_encoders_and_raw_snapshot_order_full_bytes() {
        crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
        let files = b"file:///C:/A%20B.txt\r\nfile:///D:/music.txt\r\n";
        let html = b"<b>hello</b>";
        let payloads = vec![
            (
                "text/plain;charset=utf-8".into(),
                "hello 🌍".as_bytes().to_vec(),
            ),
            ("text/html".into(), html.to_vec()),
            ("text/uri-list".into(), files.to_vec()),
            ("image/png".into(), one_pixel_png()),
        ];
        let ops = prepare_ops(&payloads).unwrap();
        assert_eq!(ops.len(), 9);
        assert_eq!(ops[0].0, crate::text_encoding::CF_UNICODETEXT);
        assert_eq!(
            ops[0].1,
            "hello 🌍"
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert_eq!(ops[1].0, crate::text_encoding::CF_LOCALE);
        assert_eq!(ops[1].1.len(), 4);
        assert_eq!(ops[2].0, crate::text_encoding::CF_TEXT);
        assert_eq!(ops[3].0, crate::text_encoding::CF_OEMTEXT);
        assert_eq!(
            crate::html::parse_cf_html(&ops[4].1).unwrap(),
            "<b>hello</b>"
        );
        assert_eq!(
            &ops[5].1[..20],
            &[20_u32, 0, 0, 0, 1]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            &ops[5].1[20..],
            "C:\\A B.txt\0D:\\music.txt\0\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            ops[6],
            (
                imp::register(imp::DROP_EFFECT_FORMAT).unwrap(),
                1_u32.to_le_bytes().to_vec()
            )
        );
        assert_eq!(ops[7].1, payloads[3].1);
        assert_eq!(
            ops[8],
            (imp::CF_DIB, crate::dib::png_to_dib(&payloads[3].1).unwrap())
        );
        let explicit = vec![
            ("text/uri-list".into(), files.to_vec()),
            (imp::DROP_EFFECT_MIME.into(), 2_u32.to_le_bytes().to_vec()),
        ];
        assert_eq!(prepare_ops(&explicit).unwrap().len(), 2);
        let framed = crate::html::build_cf_html("<p>raw</p>");
        assert_eq!(
            crate::transfer::encode_native("text/html", &framed).unwrap(),
            framed
        );
        let mut original = vec![
            (CF_UNICODETEXT, vec![65, 0, 0, 0, 99, 0]),
            (imp::CF_DIB, vec![3, 0, 2]),
            (imp::CF_HDROP, vec![4, 0, 5]),
        ];
        for name in [
            "HTML Format",
            "Rich Text Format",
            "PNG",
            imp::DROP_EFFECT_FORMAT,
            crate::optout::EXCLUDE_FORMAT,
            crate::optout::HISTORY_OPT_OUT,
            crate::optout::CLOUD_OPT_OUT,
            crate::optout::VIEWER_IGNORE,
        ] {
            original.push((imp::register(name).unwrap(), name.as_bytes().to_vec()));
        }
        let ids = crate::paste::restore_ids().unwrap();
        let mut backend = Backend::original();
        backend.data.clone_from(&original);
        let swap = begin_transaction(
            &mut backend,
            &payloads,
            true,
            &ids,
            1024,
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(backend.data, ops);
        assert_eq!(swap.saved, SnapshotKind::Available(original.clone()));
        assert!(finish(&mut backend, &swap));
        assert_eq!(backend.data, original);
    }

    // Small acceptance set B: production-shared preparation controls.
    // This suite uses the actual production prepare_ops and verifies emitted IDs/order/bytes
    // via independent expected values, not by calling the same converter to generate expectations.
    // Linux injected converter is explicitly NOT a native Windows API proof; real WideCharToMultiByte
    // behavior requires future Windows Go execution.

    #[test]
    fn b_actual_emitted_operations_and_independent_bytes() {
        crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
        for (text, unicode, ansi, oem) in [
            ("", vec![0, 0], vec![0], vec![0]),
            (
                "café",
                vec![99, 0, 97, 0, 102, 0, 0xe9, 0, 0, 0],
                vec![99, 97, 102, 0xe9, 0],
                vec![99, 97, 102, 0x82, 0],
            ),
        ] {
            let actual = prepare_ops(&[("text/plain".into(), text.as_bytes().to_vec())]).unwrap();
            assert_eq!(
                actual,
                vec![(13, unicode), (16, vec![9, 4, 0, 0]), (1, ansi), (7, oem)]
            );
        }
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_text_empty_produces_four_ops_with_nul_terminators() {
        crate::text_encoding::clear_injected_locale();
        crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
        let payloads = vec![("text/plain".into(), b"".to_vec())];
        let ops = prepare_ops(&payloads).unwrap();
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0].0, crate::text_encoding::CF_UNICODETEXT);
        assert_eq!(ops[1].0, crate::text_encoding::CF_LOCALE);
        assert_eq!(ops[2].0, crate::text_encoding::CF_TEXT);
        assert_eq!(ops[3].0, crate::text_encoding::CF_OEMTEXT);
        // Unicode: UTF-16LE NUL only
        assert_eq!(ops[0].1, vec![0, 0]);
        // Locale: 0x0409 LE
        assert_eq!(ops[1].1, 0x0409_u32.to_le_bytes().to_vec());
        // ANSI/OEM empty: single NUL byte each
        assert_eq!(ops[2].1, vec![0]);
        assert_eq!(ops[3].1, vec![0]);
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_text_e_acute_distinguishes_ansi_437_vs_oem() {
        crate::text_encoding::clear_injected_locale();
        crate::text_encoding::set_injected_locale(0x040C, 1252, 437);
        let payloads = vec![("text/plain".into(), "café".as_bytes().to_vec())];
        let ops = prepare_ops(&payloads).unwrap();
        assert_eq!(ops.len(), 4);
        // Independent expected bytes (not derived from converter under test)
        let unicode_expected: Vec<u8> = "café"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(ops[0].1, unicode_expected);
        assert_eq!(ops[1].1, 0x040C_u32.to_le_bytes().to_vec());
        // 1252: é -> 0xE9, 437: é -> 0x82 (distinct)
        assert_eq!(ops[2].1, vec![b'c', b'a', b'f', 0xE9, 0]);
        assert_eq!(ops[3].1, vec![b'c', b'a', b'f', 0x82, 0]);
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_text_multibyte_page_932_encodes_japanese() {
        crate::text_encoding::clear_injected_locale();
        crate::text_encoding::set_injected_locale(0x0411, 932, 437);
        let payloads = vec![("text/plain".into(), "あ".as_bytes().to_vec())];
        let ops = prepare_ops(&payloads).unwrap();
        assert_eq!(ops.len(), 4);
        let unicode_expected: Vec<u8> = "あ"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(ops[0].1, unicode_expected);
        // 932 Shift-JIS: あ -> 0x82 0xA0
        assert_eq!(ops[2].1, vec![0x82, 0xA0, 0]);
        // OEM still 437, unrepresentable -> '?'
        // Our fake uses '?' for unrepresentable in 437 for this char
        assert_eq!(ops[3].1, vec![b'?', 0]);
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_text_supplementary_and_replacement_preserves_unicode() {
        use crate::text_encoding::testing::{calls, Call};
        crate::text_encoding::clear_injected_locale();
        crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
        let payloads = vec![("text/plain".into(), "a🌍b".as_bytes().to_vec())];
        let ops = prepare_ops(&payloads).unwrap();
        assert_eq!(
            ops,
            vec![
                (13, vec![97, 0, 60, 216, 13, 223, 98, 0, 0, 0]),
                (16, vec![9, 4, 0, 0]),
                (1, b"a??b\0".to_vec()),
                (7, b"a??b\0".to_vec()),
            ]
        );
        let mut expected_calls = vec![Call::Lcid, Call::Ansi(0x0409), Call::Oem];
        for (cp, output) in [(1252, 0), (1252, 5), (437, 0), (437, 5)] {
            expected_calls.push(Call::Convert {
                cp,
                flags: 0x400,
                wide: vec![97, 0xD83C, 0xDF0D, 98, 0],
                count: 5,
                output,
                default_char_null: true,
                used_default_null: true,
            });
        }
        assert_eq!(calls(), expected_calls);
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_text_bmp_loss_and_literal_question_marks_remain_distinct() {
        for (text, unicode, legacy) in [
            ("a☃b", vec![97, 0, 3, 38, 98, 0, 0, 0], b"a?b\0".to_vec()),
            (
                "a??b",
                vec![97, 0, 63, 0, 63, 0, 98, 0, 0, 0],
                b"a??b\0".to_vec(),
            ),
        ] {
            crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
            let ops = prepare_ops(&[("text/plain".into(), text.as_bytes().to_vec())]).unwrap();
            assert_eq!(
                ops,
                vec![
                    (13, unicode),
                    (16, vec![9, 4, 0, 0]),
                    (1, legacy.clone()),
                    (7, legacy),
                ]
            );
        }
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_text_invalid_utf8_and_embedded_nul_fail_before_open() {
        for bad in [vec![0xFF, 0xFF], b"a\0b".to_vec()] {
            crate::text_encoding::clear_injected_locale();
            let mut backend = Backend::original();
            let original = backend.data.clone();
            let payloads = vec![("text/plain".into(), bad)];
            let err = begin_transaction(
                &mut backend,
                &payloads,
                true,
                &[CF_UNICODETEXT],
                64,
                Duration::from_secs(1),
            )
            .unwrap_err();
            assert!(
                err.primary.to_string().contains("UTF-8")
                    || err.primary.to_string().contains("NUL")
                    || err.primary.to_string().contains("payload"),
                "primary={}",
                err.primary
            );
            assert_eq!(backend.data, original);
            assert!(!backend.events.contains(&"open"));
            assert!(!backend.events.contains(&"empty"));
            crate::text_encoding::clear_injected_locale();
        }
    }

    #[test]
    fn b_text_failed_locale_conversion_sizing_fail_before_open() {
        use crate::text_encoding::testing::{inject_fault, Fault};
        let payloads = vec![("text/plain".into(), b"hi".to_vec())];
        for (lcid, ansi, oem) in [
            (0, 1252, 437),
            (0x007f, 1252, 437),
            (0x0400, 1252, 437),
            (0x0800, 1252, 437),
            (0x0c00, 1252, 437),
            (0x1000, 1252, 437),
            (0x1400, 1252, 437),
            (0x0501, 1252, 437),
            (0x09ff, 1252, 437),
            (0x05fe, 1252, 437),
            (0x105fe, 1252, 437),
            (0x0100_0409, 1252, 437),
            (0x0409, 0, 437),
            (0x0409, 1200, 437),
            (0x0409, 1252, 0),
            (0x0409, 1252, 65000),
        ] {
            crate::text_encoding::set_injected_locale(lcid, ansi, oem);
            let mut backend = Backend::original();
            let original = backend.data.clone();
            assert!(begin_transaction(
                &mut backend,
                &payloads,
                true,
                &[CF_UNICODETEXT],
                64,
                Duration::from_secs(1)
            )
            .is_err());
            assert_eq!(backend.data, original);
            assert_eq!(backend.events, [] as [&str; 0]);
        }
        for fault in [
            Fault::LocaleReturn(0),
            Fault::LocaleReturn(1),
            Fault::LocaleReturn(3),
            Fault::Size(1252, 0),
            Fault::Size(437, 0),
            Fault::Size(1252, -1),
            Fault::Write(1252, 0),
            Fault::Write(437, 0),
            Fault::Write(1252, 2),
            Fault::Write(1252, 4),
            Fault::MissingNul(1252),
            Fault::MissingNul(437),
        ] {
            crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
            inject_fault(fault);
            let mut backend = Backend::original();
            let original = backend.data.clone();
            let error = begin_transaction(
                &mut backend,
                &payloads,
                true,
                &[CF_UNICODETEXT],
                64,
                Duration::from_secs(1),
            )
            .unwrap_err();
            assert!(error.primary.to_string().contains("87"));
            assert_eq!(backend.data, original);
            assert_eq!(backend.events, [] as [&str; 0]);
        }
        // An installed-page/API error is refused rather than retried with
        // weaker flags or used as a Unicode-only publication.
        crate::text_encoding::set_injected_locale(0x0409, 12345, 437);
        inject_fault(Fault::Size(12345, 0));
        let mut backend = Backend::original();
        assert!(begin_transaction(
            &mut backend,
            &payloads,
            true,
            &[CF_UNICODETEXT],
            64,
            Duration::from_secs(1)
        )
        .is_err());
        assert_eq!(backend.events, [] as [&str; 0]);
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_text_concrete_lcid_and_actual_conversion_call_contract() {
        use crate::text_encoding::testing::{calls, Call};
        // sah-RU is a real concrete LCID; page availability is a separate check.
        for (ansi, oem, flags) in [(1252, 437, 0x400), (65001, 54936, 8)] {
            crate::text_encoding::set_injected_locale(0x0485, ansi, oem);
            let ops = prepare_ops(&[("text/plain".into(), b"hi".to_vec())]).unwrap();
            assert_eq!(ops[1], (16, vec![0x85, 4, 0, 0]));
            assert_eq!(
                calls(),
                vec![
                    Call::Lcid,
                    Call::Ansi(0x0485),
                    Call::Oem,
                    Call::Convert {
                        cp: ansi,
                        flags,
                        wide: vec![104, 105, 0],
                        count: 3,
                        output: 0,
                        default_char_null: true,
                        used_default_null: true,
                    },
                    Call::Convert {
                        cp: ansi,
                        flags,
                        wide: vec![104, 105, 0],
                        count: 3,
                        output: 3,
                        default_char_null: true,
                        used_default_null: true,
                    },
                    Call::Convert {
                        cp: oem,
                        flags,
                        wide: vec![104, 105, 0],
                        count: 3,
                        output: 0,
                        default_char_null: true,
                        used_default_null: true,
                    },
                    Call::Convert {
                        cp: oem,
                        flags,
                        wide: vec![104, 105, 0],
                        count: 3,
                        output: 3,
                        default_char_null: true,
                        used_default_null: true,
                    },
                ]
            );
        }
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    fn b_injected_converter_is_software_evidence_on_both_platforms() {
        // This test documents that Linux headless verification uses a fake injected
        // converter and does NOT prove native Windows WideCharToMultiByte behavior.
        // Real converter execution requires a Windows Go environment with actual Win32 APIs.
        crate::text_encoding::clear_injected_locale();
        crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
        let payloads = vec![("text/plain".into(), "é".as_bytes().to_vec())];
        let ops = prepare_ops(&payloads).unwrap();
        // Fake distinguishes 1252 vs 437, but on Windows the actual bytes must be verified natively.
        assert_eq!(ops[2].1, vec![0xE9, 0]);
        assert_eq!(ops[3].1, vec![0x82, 0]);
        crate::text_encoding::clear_injected_locale();
    }

    #[test]
    #[cfg(windows)]
    fn b_windows_converter_compiles_and_requires_go() {
        // This test compiles now on Windows and verifies the actual Win32 path can be invoked.
        // It requires a future Windows Go to execute and is not run on Linux.
        crate::text_encoding::clear_injected_locale();
        let payloads = vec![("text/plain".into(), "héllo 🌍".as_bytes().to_vec())];
        let ops = prepare_ops(&payloads).unwrap();
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0].0, 13);
        assert_eq!(ops[1].0, 16);
        assert_eq!(ops[2].0, 1);
        assert_eq!(ops[3].0, 7);
        // Unicode must be exact with supplementary and NUL
        let expected_unicode: Vec<u8> = "héllo 🌍"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(ops[0].1, expected_unicode);
    }

    #[test]
    fn b_text_locale_selected_once_per_batch() {
        crate::text_encoding::clear_injected_locale();
        crate::text_encoding::set_injected_locale(0x0409, 1252, 437);
        let payloads = vec![
            ("text/plain".into(), b"a".to_vec()),
            ("text/plain;charset=utf-8".into(), b"b".to_vec()),
        ];
        let ops = prepare_ops(&payloads).unwrap();
        // Two text payloads should each produce 4 ops, sharing the same LCID, total 8
        assert_eq!(ops.len(), 8);
        assert_eq!(ops[0].0, crate::text_encoding::CF_UNICODETEXT);
        assert_eq!(ops[4].0, crate::text_encoding::CF_UNICODETEXT);
        assert_eq!(ops[1].1, ops[5].1);
        let calls = crate::text_encoding::testing::calls();
        assert_eq!(
            calls
                .iter()
                .filter(|call| **call == crate::text_encoding::testing::Call::Lcid)
                .count(),
            1
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| matches!(call, crate::text_encoding::testing::Call::Ansi(_)))
                .count(),
            1
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| **call == crate::text_encoding::testing::Call::Oem)
                .count(),
            1
        );
        crate::text_encoding::clear_injected_locale();
    }
}
