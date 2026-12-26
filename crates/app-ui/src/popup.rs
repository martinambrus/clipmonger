//! Popup view-model: clips, query, selection and banner state.

use clipmonger_core::model::Clip;
use clipmonger_core::policy::is_blank_character;
use clipmonger_core::store::{ClipFacts, CompactHit, CompactKind};
use serde_json::Value;
use std::borrow::Cow;
use uuid::Uuid;

use crate::macro_text::visible_name;
use crate::{keymap, search, strings};

/// Effect the shell or bridge must execute for one key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmEffect {
    /// Nothing to do.
    None,
    /// Paste this clip through the validated target.
    Paste(Uuid),
    /// Paste this history clip as plain text.
    PastePlain(Uuid),
    /// Close the popup without acting.
    Dismiss,
    /// Ask the daemon to delete this clip.
    Remove(Uuid),
    /// Ask the daemon to pin this clip.
    Pin(Uuid),
    /// Re-fetch the list.
    Refresh,
    /// Switch to permanent group tab `1..=9`.
    GroupTab(u8),
    /// Execute this permanent clip.
    ExecPermanent(Uuid),
    /// Open the editor for this history clip.
    Edit(Uuid),
}

/// Preview-kind string id for one clip, from its MIME formats.
#[must_use]
pub fn preview_kind(clip: &Clip) -> &'static str {
    if clip.formats.iter().any(|f| f.starts_with("image/")) {
        "popup.kind_image"
    } else if clip.formats.iter().any(|f| f.contains("html")) {
        "popup.kind_html"
    } else if clip.formats.iter().any(|f| f.contains("uri-list")) {
        "popup.kind_file"
    } else if clip.formats.is_empty()
        || clip.formats.iter().any(|f| {
            f.split(';')
                .next()
                .map(str::trim)
                .is_some_and(|b| b.starts_with("text/"))
        })
    {
        "popup.kind_text"
    } else {
        "popup.kind_other"
    }
}

/// Display-only truncation for history previews.
///
/// Keeps at most `lines` lines (`popup.preview_lines`; `\n`, `\r\n` and `\r`
/// break lines, a trailing break is dropped) and at most `width` Unicode scalars
/// in total (`popup.preview_width`; line breaks do not count). The total
/// visible budget includes the deterministic ellipsis `…`, appended whenever
/// characters or lines were cut. Zero `lines` is treated as 1. Width 1 is valid and
/// yields `…` when truncation is needed. Invalid zero (reachable via manual
/// TOML edit or `CLIPMONGER_POPUP_PREVIEW_WIDTH=0` env override despite
/// validation requiring ≥1) is clamped to 1 for safe display without panic.
/// Huge widths do not preallocate huge capacity: short previews are returned
/// verbatim without allocating `width` bytes, and truncation only collects the
/// needed `width-1` scalars. Never slices UTF-8 by byte offsets.
#[must_use]
pub fn display_preview(preview: &str, width: u32, lines: u32) -> String {
    display_preview_cut(preview, width, lines).0
}

fn mark_row_whitespace(preview: &str, complete: bool) -> String {
    let normalized = preview.replace("\r\n", "\n").replace('\r', "\n");
    let leading_end = normalized.len() - normalized.trim_start().len();
    let trailing_start = normalized.trim_end().len();
    normalized
        .char_indices()
        .map(|(index, c)| {
            if index < leading_end || (complete && index >= trailing_start) {
                match c {
                    '\t' => '→',
                    '\n' => '↵',
                    _ => '·',
                }
            } else {
                c
            }
        })
        .collect()
}

fn clip_row_label_cut(
    preview: &str,
    group: Option<&str>,
    image: bool,
    complete: bool,
    width: u32,
    lines: u32,
) -> (String, bool) {
    if image && preview.chars().all(is_blank_character) {
        return (String::new(), false);
    }
    let marked = mark_row_whitespace(preview, complete);
    let label = group.map_or_else(|| marked.clone(), |group| format!("[{group}] {marked}"));
    display_preview_cut(&label, width, lines)
}

/// The label of a legacy history row, whose full search text can establish
/// whether the preview contains the end of the copy.
#[must_use]
pub fn history_row_label_cut(clip: &Clip, width: u32, lines: u32) -> (String, bool) {
    let complete = if clip.search_text.is_empty() {
        clip.preview.chars().count() < 200
    } else {
        clip.preview == clip.search_text
    };
    clip_row_label_cut(
        &clip.preview,
        None,
        preview_kind(clip) == "popup.kind_image",
        complete,
        width,
        lines,
    )
}

/// [`display_preview`] and whether it cut characters or lines (the ellipsis
/// was appended).
#[must_use]
pub fn display_preview_cut(preview: &str, width: u32, lines: u32) -> (String, bool) {
    let budget = width.max(1) as usize;
    let max_lines = lines.max(1);
    let mut out = String::new();
    let mut used = 0;
    let mut line = 1;
    let mut cut = false;
    let mut chars = preview.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        if c == '\n' || c == '\r' {
            if chars.peek().is_none() {
                break;
            }
            if line == max_lines {
                cut = true;
                break;
            }
            line += 1;
            out.push('\n');
            continue;
        }
        if used == budget {
            cut = true;
            break;
        }
        out.push(c);
        used += 1;
    }
    if cut {
        if used == budget {
            // Make room for the ellipsis inside the character budget.
            while out.ends_with('\n') {
                out.pop();
            }
            out.pop();
        }
        out.push('…');
    }
    (out, cut)
}

/// Whether a special key reaches the view-model while the search field is
/// being edited: navigation and commit keys forward, text-editing keys stay
/// with the field. Delete is the field's too, except where it has no text to
/// delete; the caller decides that from the caret.
#[must_use]
pub fn forwards_key_when_editing(name: &str) -> bool {
    matches!(
        name,
        "ArrowUp"
            | "ArrowDown"
            | "Home"
            | "End"
            | "PageUp"
            | "PageDown"
            | "Enter"
            | "Escape"
            | "F5"
            | "Insert"
            | "Menu"
    )
}

/// What applying a history-list reply did to the popup state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryApply {
    /// The reply holds a different list, which replaced the shown one.
    Changed,
    /// The reply holds the list that is shown already (an empty one included).
    Unchanged,
    /// The reply is not a history list; the state is untouched.
    Malformed,
}

/// The clips of a history-list reply body, `None` when the body is malformed.
#[must_use]
pub fn parse_history(body: &Value) -> Option<Vec<Clip>> {
    let clips = body.get("clips")?;
    serde_json::from_value::<Vec<Clip>>(clips.clone()).ok()
}

/// A history row projected by the daemon. Unlike `Clip`, it contains no
/// payload or search text; the daemon has already evaluated the full query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactRow {
    /// Quality of the first match: prefix, word boundary, interior.
    pub match_tier: u8,
    pub id: Uuid,
    pub pinned: bool,
    pub preview: String,
    /// Whether the compact scan shortened the stored preview.
    pub preview_truncated: bool,
    pub kind: CompactKind,
    pub thumbnail_hash: Option<String>,
    /// The title the user gave a history clip.
    pub title: Option<String>,
    /// When a history clip was last copied or pasted.
    pub last_used_ms: i64,
    /// What the tooltip and icon of a history clip tell.
    pub facts: ClipFacts,
    /// Permanent group of a search result that is a permanent clip.
    pub group: Option<String>,
}

impl CompactRow {
    /// The display label, leaving the original preview available for hover.
    #[must_use]
    pub fn display_label(&self, width: u32, lines: u32) -> (String, bool) {
        if let Some(title) = &self.title {
            // The content preview stays one hover away.
            let label = display_preview_cut(title, width, 1).0;
            return (label, !self.preview.chars().all(is_blank_character));
        }
        // Stored history previews stop at 200 scalars. Compact rows have no
        // full text length, so an exactly full preview may hide the true end.
        let complete =
            !self.preview_truncated && (self.group.is_some() || self.preview.chars().count() < 200);
        clip_row_label_cut(
            &self.preview,
            self.group.as_deref(),
            self.kind == CompactKind::Image,
            complete,
            width,
            lines,
        )
    }

    /// A search-result row for a permanent clip, shown by its name. The row
    /// is only painted, so its name and group are made safe to paint here.
    #[must_use]
    pub fn from_permanent(clip: &clipmonger_core::model::PermanentClip) -> Self {
        Self {
            id: clip.id,
            match_tier: 0,
            pinned: false,
            preview: visible_name(&clip.name),
            preview_truncated: false,
            kind: CompactKind::Text,
            thumbnail_hash: None,
            title: None,
            last_used_ms: 0,
            facts: ClipFacts::default(),
            group: Some(visible_name(&clip.group)),
        }
    }
}

impl TryFrom<CompactHit> for CompactRow {
    type Error = ();

    fn try_from(hit: CompactHit) -> Result<Self, Self::Error> {
        let id = Uuid::parse_str(&hit.id).map_err(|_| ())?;
        if hit.match_tier > 2
            || hit.thumbnail_hash.as_ref().is_some_and(|hash| {
                hit.kind != CompactKind::Image
                    || !clipmonger_core::model::valid_clip_content_hash(hash)
            })
        {
            return Err(());
        }
        Ok(Self {
            id,
            match_tier: hit.match_tier,
            pinned: hit.pinned,
            preview: hit.preview,
            preview_truncated: hit.preview_truncated,
            kind: hit.kind,
            thumbnail_hash: hit.thumbnail_hash,
            title: hit
                .title
                .filter(|title| !title.chars().all(is_blank_character)),
            last_used_ms: hit.last_used_ms,
            facts: hit.facts,
            group: None,
        })
    }
}

/// Number of rows a page key moves the selection.
const PAGE_ROWS: isize = 10;

/// Renderer-free popup state; the shell renders it verbatim.
#[derive(Debug)]
pub struct PopupVm {
    /// Current search text, edited through [`Self::on_key`].
    pub query: String,
    /// Selected row within [`Self::visible`].
    pub selected: usize,
    clips: Vec<Clip>,
    compact_rows: Option<Vec<CompactRow>>,
    /// Matches of a finished search across all its pages.
    result_total: Option<usize>,
    /// History size for the status line (the `sets` layout), when known.
    history_total: Option<usize>,
    current: Option<Clip>,
    offline: bool,
    paused: bool,
    /// String id of the capture note: "ignore next copy" armed, or why the
    /// latest copy was not stored, while recent.
    capture_note: Option<&'static str>,
    /// Whether the clipboard of a refused copy can be emptied, and what came
    /// of asking.
    clear_offered: bool,
    clear_note: Option<&'static str>,
    /// A popup chord another application holds. The banner is worded when it
    /// is drawn, so that it follows the selected language.
    hotkey_conflict: Option<String>,
    /// A config.toml the daemon cannot read: its path and what is used.
    settings_file: Option<(String, String)>,
    keymap: keymap::Keymap,
}

/// String id for a daemon skip reason (`status.last_skip.reason`).
fn skip_reason_text_id(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "private" => "skip.private",
        "pattern" => "skip.pattern",
        "strict" => "skip.strict",
        "blank" => "skip.blank",
        "format_limit" => "skip.format_limit",
        "short" => "skip.short",
        "app" => "skip.app",
        "skip_next" => "skip.skip_next",
        "rule" => "skip.rule",
        "allow_list" => "skip.allow_list",
        "extension_old" => "skip.extension_old",
        _ => return None,
    })
}

impl Default for PopupVm {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupVm {
    /// Build an empty, online popup with defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            query: String::new(),
            selected: 0,
            clips: Vec::new(),
            compact_rows: None,
            result_total: None,
            history_total: None,
            current: Option::None,
            offline: false,
            paused: false,
            capture_note: None,
            clear_offered: false,
            clear_note: None,
            hotkey_conflict: None,
            settings_file: None,
            keymap: keymap::Keymap::defaults(),
        }
    }

    /// Replace the clip list and reset the selection.
    pub fn set_clips(&mut self, clips: Vec<Clip>) {
        self.compact_rows = None;
        self.clips = clips;
        self.selected = 0;
        self.clamp_selection();
    }

    /// Replace the displayed compact page. Its rows are already matched by
    /// the server, including matches outside their display previews.
    pub fn set_compact_rows(&mut self, rows: Vec<CompactRow>) {
        self.clips.clear();
        self.compact_rows = Some(rows);
        self.selected = 0;
    }

    /// Set the number of search matches shown on the status line.
    /// The history size the status line shows instead of the loaded rows.
    pub fn set_history_total(&mut self, total: Option<usize>) {
        self.history_total = total;
    }

    pub fn set_result_total(&mut self, total: Option<usize>) {
        self.result_total = total;
    }

    /// The current compact page, if compact history is active.
    #[must_use]
    pub fn compact_rows(&self) -> Option<&[CompactRow]> {
        self.compact_rows.as_deref()
    }

    fn selected_id(&self) -> Option<Uuid> {
        if let Some(rows) = &self.compact_rows {
            rows.get(self.selected).map(|row| row.id)
        } else {
            self.clip_at(self.selected).map(|clip| clip.id)
        }
    }

    /// Id of the selected row when it is a permanent clip in search results.
    fn selected_permanent(&self) -> Option<Uuid> {
        self.compact_rows
            .as_ref()?
            .get(self.selected)
            .filter(|row| row.group.is_some())
            .map(|row| row.id)
    }

    /// Set the current-clipboard slot shown above the list.
    pub fn set_current(&mut self, current: Option<Clip>) {
        self.current = current;
    }

    /// Drop every clip and the search text: the history was locked.
    pub fn forget_clips(&mut self) {
        self.query.clear();
        self.selected = 0;
        self.clips.clear();
        self.compact_rows = None;
        self.result_total = None;
        self.history_total = None;
        self.current = None;
    }

    /// Read the current-clipboard slot.
    #[must_use]
    pub fn current(&self) -> Option<&Clip> {
        self.current.as_ref()
    }

    /// Mark the daemon link down or up.
    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    /// Record the popup chord another application holds (`None` clears it),
    /// from the daemon's `caps.popup_hotkey_conflict`.
    pub fn set_hotkey_conflict(&mut self, chord: Option<&str>) {
        self.hotkey_conflict = chord.map(ToString::to_string);
    }

    /// Record that the daemon cannot read config.toml, as the path and what
    /// it uses instead (`None` clears it).
    pub fn set_settings_file(&mut self, fallback: Option<(&str, &str)>) {
        self.settings_file = fallback
            .filter(|(path, using)| {
                crate::config_model::settings_file_warning(path, using).is_some()
            })
            .map(|(path, using)| (path.to_string(), using.to_string()));
    }

    /// Mark the captured target stale or valid.
    /// Stored clips in list order.
    #[must_use]
    pub fn clips(&self) -> &[Clip] {
        &self.clips
    }

    /// Apply popup.keys overrides live to the keymap.
    ///
    /// # Errors
    /// Returns the entries left out; all others are applied.
    pub fn apply_keys(
        &mut self,
        keys: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), Vec<keymap::SkippedKey>> {
        let (map, skipped) = keymap::Keymap::from_usable_keys(keys);
        self.keymap = map;
        if skipped.is_empty() {
            Ok(())
        } else {
            Err(skipped)
        }
    }

    /// Test exact native shortcut ownership before egui's clipboard translation.
    pub(crate) fn has_binding(&self, event: &keymap::KeyEvent) -> bool {
        self.keymap.has_binding(event)
    }

    /// Resolve a key event to its action via the current keymap.
    #[must_use]
    pub fn action_for(&self, event: &keymap::KeyEvent) -> Option<keymap::Action> {
        self.keymap.action_for(event)
    }

    /// The text shown beside clip line `line` (zero-based) for its row key.
    pub(crate) fn row_key_hint(&self, line: usize) -> Option<String> {
        let n = u8::try_from(line.checked_add(1)?).ok()?;
        self.keymap
            .chord_for(keymap::Action::Row(n))
            .map(|chord| crate::chord::display_chord(&chord))
    }

    /// Mark monitoring paused or running for the status line.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// The daemon's capture notes for the status line: whether "ignore next
    /// copy" is armed, and the reason (`status.last_skip.reason`) the latest
    /// copy was not stored, or `None` when it was stored or long ago.
    pub fn set_capture_notes(&mut self, skip_next: bool, last_skip: Option<&str>) {
        let note = if skip_next {
            Some("popup.skip_next_armed")
        } else {
            last_skip.and_then(skip_reason_text_id)
        };
        if note != self.capture_note {
            self.clear_note = None;
        }
        self.capture_note = note;
    }

    /// The daemon's `clear_refused` flag.
    pub fn set_clear_offered(&mut self, offered: bool) {
        if offered {
            self.clear_note = None;
        }
        self.clear_offered = offered;
    }

    /// Whether to show the "Clear clipboard" button.
    #[must_use]
    pub fn clear_offered(&self) -> bool {
        self.clear_offered
    }

    /// The daemon's answer to "Clear clipboard". The offer stays when it
    /// could not tell.
    pub fn refused_cleared(&mut self, status: &str) {
        let (note, offered) = match status {
            "emptied" => ("popup.clipboard_cleared", false),
            "changed" => ("popup.clipboard_changed", false),
            _ => ("popup.clipboard_not_cleared", true),
        };
        self.clear_note = Some(note);
        self.clear_offered = offered;
    }

    /// An answer from before the popup was closed is no longer news.
    pub fn forget_clear_note(&mut self) {
        self.clear_note = None;
    }

    /// Drop one clip after the server confirms the delete.
    pub fn remove_clip(&mut self, id: Uuid) {
        // The selected row moves up with a row deleted above it.
        let keep = self.selected_id().filter(|kept| *kept != id);
        self.clips.retain(|clip| clip.id != id);
        if let Some(rows) = &mut self.compact_rows {
            rows.retain(|row| row.id != id);
        }
        if let Some(keep) = keep {
            let row = if let Some(rows) = &self.compact_rows {
                rows.iter().position(|row| row.id == keep)
            } else {
                let visible = self.visible();
                visible.iter().position(|&i| self.clips[i].id == keep)
            };
            self.selected = row.unwrap_or(self.selected);
        }
        self.clamp_selection();
    }

    /// Apply the server-confirmed pin flag to one clip.
    pub fn apply_pin(&mut self, id: Uuid, pinned: bool) {
        if let Some(row) = self
            .compact_rows
            .as_mut()
            .and_then(|rows| rows.iter_mut().find(|row| row.id == id))
        {
            row.pinned = pinned;
        }
        if let Some(clip) = self.clips.iter_mut().find(|clip| clip.id == id) {
            clip.pinned = pinned;
        }
    }

    /// Read the stored pin flag for one clip.
    #[must_use]
    pub fn is_pinned(&self, id: Uuid) -> bool {
        self.clips.iter().any(|clip| clip.id == id && clip.pinned)
            || self
                .compact_rows
                .as_ref()
                .is_some_and(|rows| rows.iter().any(|row| row.id == id && row.pinned))
    }

    /// Replace the list from a history-list reply body.
    pub fn apply_history(&mut self, body: &Value) -> HistoryApply {
        let Some(list) = parse_history(body) else {
            return HistoryApply::Malformed;
        };
        self.compact_rows = None;
        if self.clips.len() == list.len()
            && self.clips.iter().zip(list.iter()).all(|(a, b)| {
                a.id == b.id
                    && a.preview == b.preview
                    && a.pinned == b.pinned
                    && a.content_hash == b.content_hash
                    && a.formats == b.formats
            })
        {
            return HistoryApply::Unchanged;
        }
        let prev_len = self.clips.len();
        self.clips = list;
        if self.clips.len() != prev_len {
            self.clamp_selection();
        }
        HistoryApply::Changed
    }

    /// Clip at a visible row, if any.
    #[must_use]
    pub fn clip_at(&self, row: usize) -> Option<&Clip> {
        self.visible()
            .get(row)
            .and_then(|index| self.clips.get(*index))
    }

    /// Search-filtered clip indices in list order.
    #[must_use]
    pub fn visible(&self) -> Vec<usize> {
        self.compact_rows.as_ref().map_or_else(
            || search::filter_clips(&self.clips, &self.query),
            |rows| (0..rows.len()).collect(),
        )
    }

    /// Whether the banner is an alert drawn in the error colour: an
    /// unreadable config.toml, or a popup chord another application holds.
    #[must_use]
    pub fn banner_alert(&self) -> bool {
        !self.offline && (self.settings_file.is_some() || self.hotkey_conflict.is_some())
    }

    /// Banner text for the current state, empty when all is well.
    #[must_use]
    pub fn banner(&self) -> Cow<'_, str> {
        if self.offline {
            return strings::text("popup.offline").into();
        }
        if let Some(warning) = self
            .settings_file
            .as_ref()
            .and_then(|(path, using)| crate::config_model::settings_file_warning(path, using))
        {
            return warning.into();
        }
        self.hotkey_conflict
            .as_ref()
            .map_or(Cow::Borrowed(""), |chord| {
                strings::text("popup.hotkey_conflict")
                    .replace("{chord}", chord)
                    .into()
            })
    }

    /// Status line: paused note, or item count followed by a capture note
    /// ("ignore next copy" armed, or why the latest copy was not stored).
    #[must_use]
    pub fn status_line(&self) -> String {
        if self.paused {
            return strings::text("popup.paused").to_string();
        }
        let count = if let Some(total) = self.result_total {
            strings::counted("popup.results", total)
        } else {
            let total = self
                .history_total
                .or_else(|| self.compact_rows.as_ref().map(Vec::len))
                .unwrap_or(self.clips.len());
            strings::counted("popup.count", total)
        };
        match self.clear_note.or(self.capture_note) {
            Some(id) => format!("{count} · {}", strings::text(id)),
            None => count,
        }
    }

    /// Clamp the selection into the visible rows.
    pub(crate) fn clamp_selection(&mut self) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len.saturating_sub(1);
        }
    }

    /// Move the selection by a signed row delta.
    fn move_selection(&mut self, delta: isize) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let last = len.saturating_sub(1);
        self.selected = self
            .selected
            .min(last)
            .saturating_add_signed(delta)
            .min(last);
    }

    /// Handle one key press and report the resulting effect.
    #[allow(clippy::needless_pass_by_value)]
    pub fn on_key(&mut self, event: keymap::KeyEvent) -> VmEffect {
        if event.key == "Backspace" && !event.ctrl && !event.alt && !event.super_key {
            self.query.pop();
            self.clamp_selection();
            return VmEffect::None;
        }
        let Some(action) = self.keymap.action_for(&event) else {
            return VmEffect::None;
        };
        self.on_action(action)
    }

    /// Apply an already resolved action to the history list.
    pub fn on_action(&mut self, action: keymap::Action) -> VmEffect {
        match action {
            keymap::Action::NavigateUp => {
                self.move_selection(-1);
                VmEffect::None
            }
            keymap::Action::NavigateDown => {
                self.move_selection(1);
                VmEffect::None
            }
            keymap::Action::PageUp => {
                self.move_selection(-PAGE_ROWS);
                VmEffect::None
            }
            keymap::Action::PageDown => {
                self.move_selection(PAGE_ROWS);
                VmEffect::None
            }
            keymap::Action::Home => {
                self.selected = 0;
                VmEffect::None
            }
            keymap::Action::End => {
                let len = self.visible().len();
                self.selected = len.saturating_sub(1);
                VmEffect::None
            }
            keymap::Action::TypeChar(c) => {
                self.query.push(c);
                self.clamp_selection();
                VmEffect::None
            }
            keymap::Action::Paste => {
                if let Some(id) = self.selected_permanent() {
                    return VmEffect::ExecPermanent(id);
                }
                self.selected_id().map_or(VmEffect::None, VmEffect::Paste)
            }
            keymap::Action::PasteInto => match self.on_action(keymap::Action::Paste) {
                VmEffect::Paste(id) => VmEffect::PastePlain(id),
                effect => effect,
            },
            keymap::Action::Row(n) => {
                let row = usize::from(n.saturating_sub(1));
                if row >= self.visible().len() {
                    return VmEffect::None;
                }
                self.selected = row;
                self.on_action(keymap::Action::Paste)
            }
            keymap::Action::Dismiss => VmEffect::Dismiss,
            keymap::Action::Remove if self.selected_permanent().is_none() => {
                self.selected_id().map_or(VmEffect::None, VmEffect::Remove)
            }
            keymap::Action::Pin if self.selected_permanent().is_none() => {
                self.selected_id().map_or(VmEffect::None, VmEffect::Pin)
            }
            keymap::Action::Edit if self.selected_permanent().is_none() => {
                self.selected_id().map_or(VmEffect::None, VmEffect::Edit)
            }
            keymap::Action::Refresh => VmEffect::Refresh,
            keymap::Action::GroupTab(n) => VmEffect::GroupTab(n),
            keymap::Action::Remove
            | keymap::Action::Pin
            | keymap::Action::Edit
            | keymap::Action::Select
            | keymap::Action::Menu
            | keymap::Action::None => VmEffect::None,
        }
    }
}

#[cfg(test)]
mod compact_row_tests {
    use super::*;

    #[test]
    fn status_line_counts_one_in_the_singular() {
        let mut vm = PopupVm::new();
        vm.set_history_total(Some(1));
        assert_eq!(vm.status_line(), "1 item");
        vm.set_result_total(Some(1));
        assert_eq!(vm.status_line(), "1 result");
    }

    #[test]
    fn status_line_carries_the_capture_note() {
        let mut vm = PopupVm::new();
        let count = strings::text("popup.count").replace("{count}", "0");
        assert_eq!(vm.status_line(), count);
        vm.set_capture_notes(false, Some("pattern"));
        assert_eq!(
            vm.status_line(),
            format!("{count} · {}", strings::text("skip.pattern"))
        );
        vm.set_capture_notes(true, Some("pattern"));
        assert_eq!(
            vm.status_line(),
            format!("{count} · {}", strings::text("popup.skip_next_armed")),
            "an armed skip is the more useful note"
        );
        vm.set_capture_notes(false, Some("no-such-reason"));
        assert_eq!(vm.status_line(), count);
        vm.set_paused(true);
        vm.set_capture_notes(true, Some("app"));
        assert_eq!(vm.status_line(), strings::text("popup.paused"));
    }
    #[test]
    fn server_matches_are_not_filtered_by_preview_and_actions_use_row_id() {
        let id = Uuid::from_u128(42);
        let mut vm = PopupVm::new();
        vm.query = "match beyond preview".into();
        vm.set_compact_rows(vec![CompactRow {
            match_tier: 0,
            id,
            pinned: false,
            preview: "short".into(),
            preview_truncated: false,
            kind: CompactKind::Text,
            thumbnail_hash: None,
            title: None,
            last_used_ms: 0,
            facts: ClipFacts::default(),
            group: None,
        }]);
        assert_eq!(vm.visible(), vec![0]);
        assert_eq!(vm.on_action(keymap::Action::Paste), VmEffect::Paste(id));
        assert_eq!(vm.on_action(keymap::Action::Pin), VmEffect::Pin(id));
        vm.apply_pin(id, true);
        assert!(vm.is_pinned(id));
        vm.remove_clip(id);
        assert_eq!(vm.visible(), [] as [usize; 0]);
    }

    #[test]
    fn permanent_results_execute_and_cannot_be_pinned_or_deleted() {
        let id = Uuid::from_u128(7);
        let mut vm = PopupVm::new();
        vm.query = "logo".into();
        vm.set_compact_rows(vec![CompactRow {
            match_tier: 0,
            id,
            pinned: false,
            preview: "Company logo".into(),
            preview_truncated: false,
            kind: CompactKind::Text,
            thumbnail_hash: None,
            title: None,
            last_used_ms: 0,
            facts: clipmonger_core::store::ClipFacts::default(),
            group: Some("Brand".into()),
        }]);
        assert_eq!(
            vm.on_action(keymap::Action::Paste),
            VmEffect::ExecPermanent(id)
        );
        assert_eq!(vm.on_action(keymap::Action::Pin), VmEffect::None);
        assert_eq!(vm.on_action(keymap::Action::Remove), VmEffect::None);
    }
}

#[cfg(test)]
mod display_preview_tests {
    use super::display_preview;

    #[test]
    fn empty_and_short_preserved() {
        assert_eq!(display_preview("", 5, 1), "");
        assert_eq!(display_preview("hi", 80, 1), "hi");
        assert_eq!(display_preview("abc", 3, 1), "abc");
    }

    #[test]
    fn width_one_ellipsis() {
        assert_eq!(display_preview("abcdef", 1, 1), "…");
        assert_eq!(display_preview("a", 1, 1), "a");
        assert_eq!(display_preview("", 1, 1), "");
    }

    #[test]
    fn truncates_with_ellipsis_budget() {
        assert_eq!(display_preview("abcdefghij", 5, 1), "abcd…");
        assert_eq!(display_preview("abcdefghij", 5, 1).chars().count(), 5);
    }

    #[test]
    fn multibyte_scalar() {
        let preview = "🦀🦀🦀🦀🦀🦀🦀🦀🦀🦀";
        assert_eq!(display_preview(preview, 5, 1), "🦀🦀🦀🦀…");
        assert_eq!(display_preview(preview, 5, 1).chars().count(), 5);
    }

    #[test]
    fn zero_safe() {
        // invalid zero treated as 1
        assert_eq!(display_preview("abcdef", 0, 1), "…");
        assert_eq!(display_preview("", 0, 1), "");
        assert_eq!(display_preview("a", 0, 1), "a");
    }

    #[test]
    fn huge_width_no_huge_alloc() {
        let short = "abc";
        // huge width should return verbatim without allocating huge capacity
        assert_eq!(display_preview(short, 1_000_000, 1), "abc");
        let long = "x".repeat(200);
        assert_eq!(display_preview(&long, 1_000_000, 1), long);
    }

    #[test]
    fn multiline_keeps_lines_and_counts_only_chars() {
        assert_eq!(display_preview("ab\ncd", 80, 3), "ab\ncd");
        assert_eq!(display_preview("ab\ncd\nef\ngh", 80, 3), "ab\ncd\nef…");
        assert_eq!(display_preview("ab\ncd\nef", 80, 1), "ab…");
        // Line breaks do not count toward the width.
        assert_eq!(display_preview("ab\ncd", 4, 3), "ab\ncd");
        assert_eq!(display_preview("ab\ncdef", 4, 3), "ab\nc…");
        assert_eq!(display_preview("ab\ncd", 1, 3), "…");
    }

    #[test]
    fn crlf_and_trailing_break() {
        assert_eq!(display_preview("ab\r\ncd\r\n", 80, 3), "ab\ncd");
        assert_eq!(display_preview("ab\rcd", 80, 3), "ab\ncd");
        assert_eq!(display_preview("ab\n", 80, 1), "ab");
        assert_eq!(display_preview("ab\r\n\r\ncd", 80, 1), "ab…");
    }

    #[test]
    fn zero_lines_is_one() {
        assert_eq!(display_preview("ab\ncd", 80, 0), "ab…");
    }

    #[test]
    fn does_not_slice_bytes() {
        let s = "a🦀b";
        // ensure truncation respects char boundaries, not bytes
        let out = display_preview(s, 2, 1);
        assert_eq!(out, "a…");
        assert_eq!(out.chars().count(), 2);
    }

    #[test]
    fn cut_flag_follows_the_ellipsis() {
        use super::display_preview_cut;
        // Normalized but complete previews are not cut.
        assert_eq!(
            display_preview_cut("ab\r\ncd\n", 80, 3),
            ("ab\ncd".into(), false)
        );
        assert_eq!(display_preview_cut("", 1, 1), (String::new(), false));
        // A preview that itself ends in an ellipsis is not cut either.
        assert_eq!(display_preview_cut("ab…", 80, 1), ("ab…".into(), false));
        assert_eq!(display_preview_cut("abcdef", 4, 1), ("abc…".into(), true));
        assert_eq!(display_preview_cut("ab\ncd", 80, 1), ("ab…".into(), true));
    }
}

#[cfg(test)]
mod drop_blank_tests {
    #[test]
    fn drop_blank_status_text() {
        let mut vm = super::PopupVm::new();
        vm.set_capture_notes(false, Some("blank"));
        assert!(vm
            .status_line()
            .contains("last copy not stored: only spaces"));
    }
}

#[cfg(test)]
mod whitespace_row_tests {
    fn row_label(preview: &str, width: u32, lines: u32) -> (String, bool) {
        let clip = serde_json::from_value(serde_json::json!({
            "id": uuid::Uuid::from_u128(1), "created_ms": 1, "source_os": "test",
            "preview": preview, "search_text": preview, "formats": ["text/plain"],
            "rev": {"wall_ms": 1, "dev": "test"}
        }))
        .unwrap();
        super::history_row_label_cut(&clip, width, lines)
    }

    #[test]
    fn leading_whitespace() {
        assert_eq!(row_label(" \t\nfoo", 80, 1).0, "·→↵foo");
        assert_eq!(row_label("\u{a0}foo\u{2003}", 80, 1).0, "·foo·");
    }

    #[test]
    fn trailing_whitespace() {
        assert_eq!(row_label("foo \t\n", 80, 1).0, "foo·→↵");
        assert_eq!(row_label("foo\r\n", 80, 1).0, "foo↵");
    }

    #[test]
    fn both_boundaries_and_interior() {
        assert_eq!(
            row_label(" \tfoo bar\tbaz\nend \n", 80, 3).0,
            "·→foo bar\tbaz\nend·↵"
        );
        assert_eq!(row_label("foo bar\tbaz\nend", 80, 3).0, "foo bar\tbaz\nend");
    }

    #[test]
    fn empty_and_all_blank() {
        assert_eq!(row_label("", 80, 1), (String::new(), false));
        assert_eq!(row_label(" \t\n", 80, 1), ("·→↵".into(), false));
    }

    #[test]
    fn legacy_rows_use_full_text_and_hide_blank_picture_marks() {
        let mut clip: clipmonger_core::model::Clip = serde_json::from_value(serde_json::json!({
            "id": uuid::Uuid::from_u128(1), "created_ms": 1, "source_os": "test",
            "preview": " \t\n", "formats": ["image/png", "text/plain"],
            "rev": {"wall_ms": 1, "dev": "test"}
        }))
        .unwrap();
        assert_eq!(super::history_row_label_cut(&clip, 512, 1).0, "");
        clip.preview = "\u{200b}\u{feff}".into();
        assert_eq!(super::history_row_label_cut(&clip, 512, 1).0, "");
        clip.preview = " foo ".into();
        clip.search_text.clone_from(&clip.preview);
        assert_eq!(super::history_row_label_cut(&clip, 512, 1).0, "·foo·");
        clip.preview = format!(" {} ", "x".repeat(198));
        clip.search_text = format!("{}rest", clip.preview);
        assert_eq!(
            super::history_row_label_cut(&clip, 512, 1).0,
            format!("·{}", &clip.preview[1..])
        );
        clip.search_text.clone_from(&clip.preview);
        assert_eq!(
            super::history_row_label_cut(&clip, 512, 1).0,
            format!("·{}·", "x".repeat(198))
        );
    }

    #[test]
    fn long_permanent_names_still_mark_their_true_end() {
        let row = super::CompactRow {
            match_tier: 0,
            id: uuid::Uuid::from_u128(1),
            pinned: false,
            preview: format!(" {} ", "x".repeat(198)),
            preview_truncated: false,
            kind: clipmonger_core::store::CompactKind::Text,
            thumbnail_hash: None,
            title: None,
            last_used_ms: 0,
            facts: clipmonger_core::store::ClipFacts::default(),
            group: Some("Group".into()),
        };
        assert_eq!(
            row.display_label(512, 1).0,
            format!("[Group] ·{}·", "x".repeat(198))
        );
    }

    #[test]
    fn marks_precede_truncation() {
        assert_eq!(row_label(" foo  ", 4, 1), ("·fo…".into(), true));
        assert_eq!(row_label("foo \t", 4, 1), ("foo…".into(), true));
        assert_eq!(row_label("foo ", 4, 1), ("foo·".into(), false));
        assert_eq!(row_label(" \n", 0, 0), ("…".into(), true));
    }

    #[test]
    fn rule_refusals_have_a_text_of_their_own() {
        for (reason, text) in [
            (
                "rule",
                "last copy not stored: blocked by a rule for this program",
            ),
            (
                "allow_list",
                "last copy not stored: not from a listed program",
            ),
            (
                "extension_old",
                "last copy not stored: its program is unknown until you log out and in again",
            ),
        ] {
            let id = super::skip_reason_text_id(reason);
            assert_eq!(id.map(crate::strings::text), Some(text), "{reason}");
        }
    }
}

#[cfg(test)]
mod settings_file_banner_tests {
    #[test]
    fn an_unreadable_settings_file_outranks_the_hotkey_and_not_offline() {
        let mut vm = super::PopupVm::new();
        vm.set_hotkey_conflict(Some("Ctrl+Alt+V"));
        vm.set_settings_file(Some(("/p/config.toml", "last_good")));
        assert!(vm.banner_alert());
        assert_eq!(
            vm.banner(),
            "Clipmonger cannot read /p/config.toml. It uses your last readable settings until \
             the file is fixed."
        );
        vm.set_settings_file(Some(("/p/config.toml", "nothing")));
        assert_eq!(
            vm.banner(),
            "Clipmonger cannot read /p/config.toml. No copies are stored until the file is fixed."
        );
        vm.set_offline(true);
        assert!(!vm.banner_alert());
        assert!(!vm.banner().contains("config.toml"));
        vm.set_offline(false);
        vm.set_settings_file(None);
        assert!(vm.banner().contains("Ctrl+Alt+V"));
    }
}
