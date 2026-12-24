//! One bounded compact-history request at a time.
use crate::ipc_bridge::{CompactRequest, UiCmd};
use crate::popup::CompactRow;
use clipmonger_core::search_matcher::{SearchMode, SearchPattern};
use clipmonger_ipc::proto::methods::{
    HistoryCompactCancelParams, HistoryCompactParams, HistoryCompactResult,
};

/// Rows on one page of search results, the same as a page of history.
pub(super) const RESULT_PAGE_ROWS: usize = 32;

// These flags represent independent request and coverage properties.
#[allow(clippy::struct_excessive_bools)]
pub(super) struct Compact {
    owner: Option<u64>,
    generation: u64,
    request: u64,
    restore_epoch: u64,
    page: u64,
    query: String,
    mode: SearchMode,
    // A fallback changes the scan mode while edits keep the configured mode.
    input_mode: SearchMode,
    fuzzy_fallback_enabled: bool,
    showing_fuzzy_fallback: bool,
    pattern: Option<SearchPattern>,
    regex_error: Option<String>,
    cursor: Option<String>,
    pending: Option<CompactRequest>,
    wanted: bool,
    /// Every match of the current search; `page` indexes pages of it.
    results: Vec<CompactRow>,
    /// History scans return every pinned row first (the `sets` layout).
    pinned_first: bool,
    /// Unpinned history clips, from the first step of a pinned-first scan.
    unpinned_total: Option<u64>,
    /// Deleted clips, kept out of replies that may be older than the delete.
    deleted: std::collections::HashSet<uuid::Uuid>,
    pub loading: bool,
    pub done: bool,
    pub error: bool,
    pub error_code: Option<String>,
    pub uri_search_incomplete: bool,
}
impl Compact {
    pub fn new() -> Self {
        Self {
            owner: clipmonger_core::entropy::random_u64().ok(),
            generation: 0,
            request: 0,
            restore_epoch: 0,
            page: 0,
            query: String::new(),
            mode: SearchMode::default(),
            input_mode: SearchMode::default(),
            fuzzy_fallback_enabled: true,
            showing_fuzzy_fallback: false,
            pattern: None,
            regex_error: None,
            cursor: None,
            pending: None,
            wanted: false,
            results: Vec::new(),
            pinned_first: false,
            unpinned_total: None,
            deleted: std::collections::HashSet::new(),
            loading: false,
            done: false,
            error: false,
            error_code: None,
            uri_search_incomplete: false,
        }
    }
    fn cancel(&self, cursor: String, query: String, generation: u64) -> Option<UiCmd> {
        Some(UiCmd::CancelCompactHistory(HistoryCompactCancelParams {
            owner: self.owner?,
            generation,
            query,
            cursor,
        }))
    }
    pub fn reset(&mut self, mut query: String, active: bool, restore: bool) -> Option<UiCmd> {
        let cancel = self
            .cursor
            .take()
            .and_then(|c| self.cancel(c, self.query.clone(), self.generation));
        let next = self.generation.checked_add(1);
        let restore_next = if restore {
            self.restore_epoch.checked_add(1)
        } else {
            Some(self.restore_epoch)
        };
        if let Some(epoch) = restore_next {
            self.restore_epoch = epoch;
        }
        if self.mode.effective_query(&query).is_empty() {
            query.clear();
        }
        let compiled = SearchPattern::new(&query, self.mode);
        self.regex_error = compiled
            .as_ref()
            .err()
            .map(|error| regex_error_line(&error.to_string()));
        self.pattern = compiled.ok();
        self.showing_fuzzy_fallback = false;
        self.query = query;
        self.page = 0;
        self.results.clear();
        self.unpinned_total = None;
        // A request still out may be older than a delete. After a restore its
        // reply is dropped, and a restored clip has to show.
        if restore || self.pending.is_none() {
            self.deleted.clear();
        }
        self.done = false;
        self.error = next.is_none()
            || restore_next.is_none()
            || self.owner.is_none()
            || self.regex_error.is_some();
        self.error_code = self
            .regex_error
            .as_ref()
            .map(|_| "invalid_regex".to_owned());
        self.wanted = active && !self.error;
        self.loading = self.wanted;
        if let Some(next) = next {
            self.generation = next;
        }
        cancel
    }
    pub fn configure_search(&mut self, mode: SearchMode, fallback: bool) {
        self.mode = mode;
        self.input_mode = mode;
        self.fuzzy_fallback_enabled = fallback;
    }
    pub fn configure_fuzzy_fallback(&mut self) {
        self.mode = SearchMode::Fuzzy;
        self.fuzzy_fallback_enabled = false;
    }
    pub fn pattern(&self) -> Option<&SearchPattern> {
        self.pattern.as_ref()
    }
    pub fn search_status(&self) -> Option<String> {
        if let Some(message) = &self.regex_error {
            Some(format!(
                "{}: {message}",
                crate::strings::text("popup.invalid_regex")
            ))
        } else {
            (self.showing_fuzzy_fallback && self.done && !self.results.is_empty())
                .then(|| crate::strings::text("popup.fuzzy_fallback").to_owned())
        }
    }
    pub fn needs_fuzzy_fallback(&self) -> bool {
        self.fuzzy_fallback_enabled
            && !self.query.trim().is_empty()
            && self.done
            && !self.error
            && self.results.is_empty()
            && matches!(self.mode, SearchMode::Substring | SearchMode::Words)
    }
    pub fn mark_fuzzy_fallback(&mut self) {
        self.showing_fuzzy_fallback = true;
    }
    pub fn effective_query<'a>(&self, query: &'a str) -> &'a str {
        self.input_mode.effective_query(query)
    }
    pub fn query_is_empty(&self, query: &str) -> bool {
        self.effective_query(query).is_empty()
    }
    pub fn query_matches(&self, query: &str) -> bool {
        self.query == self.effective_query(query)
    }
    pub fn matches(&self, tag: &CompactRequest) -> bool {
        tag.params.generation == self.generation
            && tag.restore_epoch == self.restore_epoch
            && tag.page == self.page
            && tag.params.query == self.query
    }
    pub fn accepts(&self, tag: &CompactRequest) -> bool {
        self.pending.as_ref() == Some(tag) && self.matches(tag)
    }
    /// Whether history scans from the next reset list pinned rows first.
    pub fn set_pinned_first(&mut self, pinned_first: bool) {
        self.pinned_first = pinned_first;
    }
    /// Unpinned history clips, as the first step of a pinned-first scan
    /// reported them.
    pub fn unpinned_total(&self) -> Option<usize> {
        self.unpinned_total
            .and_then(|total| usize::try_from(total).ok())
    }
    /// Every match of a finished search, permanents first.
    pub fn all_results(&self) -> &[CompactRow] {
        &self.results
    }
    pub fn on_first_page(&self) -> bool {
        self.page == 0
    }
    /// Whether this is a search: every match is collected before the first
    /// page shows, unlike history, which is browsed one scan step at a time.
    pub fn searching(&self) -> bool {
        !self.query.is_empty()
    }
    /// Put rows found outside the history (permanents) before its matches.
    pub fn seed_results(&mut self, rows: Vec<CompactRow>) {
        self.results = rows;
    }
    /// The number of matches, once the search has finished.
    pub fn results_total(&self) -> Option<usize> {
        (self.searching() && self.done).then_some(self.results.len())
    }
    /// One-based result page and the number of result pages.
    pub fn result_page(&self) -> (u64, u64) {
        (
            self.page.saturating_add(1),
            (self.results.len().div_ceil(RESULT_PAGE_ROWS).max(1)) as u64,
        )
    }
    fn results_page(&self) -> Vec<CompactRow> {
        usize::try_from(self.page)
            .ok()
            .and_then(|page| page.checked_mul(RESULT_PAGE_ROWS))
            .map_or_else(Vec::new, |start| {
                self.results
                    .iter()
                    .skip(start)
                    .take(RESULT_PAGE_ROWS)
                    .cloned()
                    .collect()
            })
    }
    /// Move to result page `page` (zero-based) of a finished search and
    /// return its rows; `None` when there is no such page.
    pub fn turn_results(&mut self, page: u64) -> Option<Vec<CompactRow>> {
        if !self.searching() || !self.done || page >= self.result_page().1 {
            return None;
        }
        self.page = page;
        Some(self.results_page())
    }
    /// Zero-based index of the current result page.
    pub fn page_index(&self) -> u64 {
        self.page
    }
    pub fn forget_result(&mut self, id: uuid::Uuid) {
        self.results.retain(|row| row.id != id);
    }
    /// Whether the running scan has yet to report `unpinned_total`.
    pub fn awaiting_total(&self) -> bool {
        self.pinned_first
            && self
                .pending
                .as_ref()
                .is_some_and(|tag| tag.params.cursor.is_none() && self.matches(tag))
            && self.query.is_empty()
    }
    /// Count a deleted clip out of the history. `loose` says whether a loaded
    /// row was one that is not pinned; `None` for a clip not loaded, which
    /// can only be one of those while more rows are to come. A clip told of
    /// twice (the reply and the push) counts once, and `true` the first time.
    pub fn forget_history(&mut self, id: uuid::Uuid, loose: Option<bool>) -> bool {
        let first = self.deleted.insert(id);
        if first && loose.unwrap_or(!self.done) {
            self.unpinned_total = self.unpinned_total.map(|total| total.saturating_sub(1));
        }
        first
    }
    pub fn pin_result(&mut self, id: uuid::Uuid, pinned: bool) {
        if let Some(row) = self.results.iter_mut().find(|row| row.id == id) {
            row.pinned = pinned;
        }
    }
    pub fn next_page(&mut self) {
        if !self.loading && !self.done && self.cursor.is_some() {
            if let Some(page) = self.page.checked_add(1) {
                self.page = page;
                self.wanted = true;
                self.loading = true;
            } else {
                self.error = true;
            }
        }
    }
    pub fn command(&mut self) -> Option<UiCmd> {
        if !self.wanted || self.pending.is_some() {
            return None;
        }
        let Some(request) = self.request.checked_add(1) else {
            self.error = true;
            self.loading = false;
            self.wanted = false;
            return None;
        };
        self.request = request;
        let tag = CompactRequest {
            params: HistoryCompactParams {
                search_mode: if self.query.is_empty() {
                    SearchMode::Substring
                } else {
                    self.mode
                },
                owner: self.owner?,
                generation: self.generation,
                query: self.query.clone(),
                cursor: self.cursor.clone(),
                byte_budget: 65536,
                candidate_budget: 32,
                row_budget: 50,
                pinned_first: self.pinned_first && self.query.is_empty(),
            },
            page: self.page,
            request,
            restore_epoch: self.restore_epoch,
        };
        self.pending = Some(tag.clone());
        self.wanted = false;
        Some(UiCmd::CompactHistory(tag))
    }
    fn record_scan_error(&mut self, error: &clipmonger_ipc::proto::IpcError) {
        self.error_code = Some(error.code.clone());
        if error.code == "invalid_regex" {
            self.regex_error = Some(regex_error_line(&error.message));
        }
    }
    pub fn result(
        &mut self,
        tag: CompactRequest,
        result: Result<serde_json::Value, clipmonger_ipc::proto::IpcError>,
    ) -> (Option<Vec<CompactRow>>, Option<UiCmd>) {
        if self.pending.as_ref() != Some(&tag) {
            let stale =
                tag.params.generation != self.generation || tag.restore_epoch != self.restore_epoch;
            let cancel = if stale {
                result
                    .ok()
                    .and_then(|body| serde_json::from_value::<HistoryCompactResult>(body).ok())
                    .and_then(|body| body.cursor)
                    .and_then(|cursor| self.cancel(cursor, tag.params.query, tag.params.generation))
            } else {
                None
            };
            return (None, cancel);
        }
        self.pending = None;
        let stale = tag.params.generation != self.generation
            || tag.restore_epoch != self.restore_epoch
            || tag.page != self.page
            || tag.params.query != self.query;
        if stale {
            let cancel = result
                .ok()
                .and_then(|body| serde_json::from_value::<HistoryCompactResult>(body).ok())
                .and_then(|body| body.cursor)
                .and_then(|cursor| self.cancel(cursor, tag.params.query, tag.params.generation));
            return (None, cancel);
        }
        if let Err(error) = &result {
            self.record_scan_error(error);
        }
        let returned_cursor = result
            .as_ref()
            .ok()
            .and_then(|body| body.get("cursor"))
            .and_then(serde_json::Value::as_str)
            .filter(|cursor| cursor.len() <= 128)
            .map(str::to_owned);
        let parsed = result
            .ok()
            .and_then(|body| serde_json::from_value::<HistoryCompactResult>(body).ok())
            .filter(|body| {
                body.owner == tag.params.owner
                    && body.generation == tag.params.generation
                    && body.rows.len() <= 50
                    && body.done == body.cursor.is_none()
            });
        let Some(parsed) = parsed else {
            self.error = true;
            self.loading = false;
            let cancel =
                self.cursor.take().or(returned_cursor).and_then(|cursor| {
                    self.cancel(cursor, tag.params.query, tag.params.generation)
                });
            return (None, cancel);
        };
        let rows: Result<Vec<_>, _> = parsed.rows.into_iter().map(CompactRow::try_from).collect();
        let Ok(mut rows) = rows else {
            self.error = true;
            self.loading = false;
            return (
                None,
                parsed.cursor.and_then(|cursor| {
                    self.cancel(cursor, tag.params.query, tag.params.generation)
                }),
            );
        };
        // The scan reads a snapshot, so even a later page can hold them.
        rows.retain(|row| !self.deleted.contains(&row.id));
        self.cursor = parsed.cursor;
        if parsed.unpinned_total.is_some() {
            self.unpinned_total = parsed.unpinned_total;
        }
        self.uri_search_incomplete = parsed.uri_search_incomplete;
        self.done = parsed.done;
        if self.searching() {
            self.results.extend(rows);
            if self.done {
                // Search rows stay hidden until completion, so a late prefix
                // match cannot move a row under the current selection.
                self.results
                    .sort_by_key(|row| (row.group.is_none(), row.match_tier));
            }
            self.loading = !self.done;
            self.wanted = self.loading;
            return (self.done.then(|| self.results_page()), None);
        }
        self.loading = rows.is_empty() && !self.done;
        self.wanted = self.loading;
        if self.loading {
            (None, None)
        } else {
            (Some(rows), None)
        }
    }
}

/// The one line of a `regex` error worth showing in the status line. The
/// crate's message is a block (pattern, caret, then `error: <reason>`); its
/// last non-empty line holds the reason.
fn regex_error_line(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default()
        .trim_start_matches("error: ")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn command(state: &mut Compact) -> CompactRequest {
        match state.command().expect("request") {
            UiCmd::CompactHistory(tag) => tag,
            _ => panic!("wrong command"),
        }
    }
    #[allow(clippy::needless_pass_by_value)] // Fixtures construct owned JSON rows.
    fn reply(
        tag: &CompactRequest,
        cursor: Option<&str>,
        rows: Vec<serde_json::Value>,
    ) -> serde_json::Value {
        json!({"owner": tag.params.owner, "generation":tag.params.generation, "rows":rows, "cursor":cursor, "done":cursor.is_none(), "bytes_read":0, "candidates":0})
    }
    fn row() -> serde_json::Value {
        json!({"id":"00000000-0000-0000-0000-000000000001","pinned":false,"last_used_ms":1,"preview":"short","preview_truncated":true,"kind":"image","thumbnail_hash":"af63dc4c8601ec8c"})
    }
    #[test]
    fn fix1_whitespace_words_and_fuzzy_browse_without_fallback() {
        for mode in [SearchMode::Words, SearchMode::Fuzzy] {
            let mut state = Compact::new();
            state.configure_search(mode, true);
            state.reset(" \t\n".into(), true, false);
            assert!(!state.searching());
            let tag = command(&mut state);
            assert_eq!(tag.params.query, "");
            assert_eq!(tag.params.search_mode, SearchMode::Substring);
            state.result(tag.clone(), Ok(reply(&tag, None, vec![])));
            assert!(!state.needs_fuzzy_fallback());
        }
    }

    #[test]
    fn fix1_empty_fuzzy_retry_has_no_success_status() {
        let mut state = Compact::new();
        state.configure_search(SearchMode::Fuzzy, false);
        state.reset("absent".into(), true, false);
        state.mark_fuzzy_fallback();
        let tag = command(&mut state);
        state.result(tag.clone(), Ok(reply(&tag, None, vec![])));
        assert!(state.search_status().is_none());
    }

    #[test]
    fn fix1_query_edit_during_fallback_discards_old_reply() {
        let mut state = Compact::new();
        state.configure_search(SearchMode::Fuzzy, false);
        state.reset("old".into(), true, false);
        state.mark_fuzzy_fallback();
        let old = command(&mut state);
        state.configure_search(SearchMode::Words, true);
        state.reset("new".into(), true, false);
        assert!(state
            .result(old.clone(), Ok(reply(&old, None, vec![row()])))
            .0
            .is_none());
        let new = command(&mut state);
        assert_eq!(new.params.query, "new");
        assert_eq!(new.params.search_mode, SearchMode::Words);
        assert!(state.search_status().is_none());
    }

    #[test]
    fn invalid_regex_stops_requests_and_reports_error() {
        use clipmonger_core::search_matcher::SearchMode;
        let mut state = Compact::new();
        state.configure_search(SearchMode::Regex, true);
        state.reset("[".into(), true, false);
        assert!(state.command().is_none());
        assert!(state.search_status().unwrap().contains("regex"));
        assert_eq!(state.all_results(), &[] as &[CompactRow]);
    }

    #[test]
    fn daemon_regex_error_shows_the_reason_line() {
        let real = clipmonger_core::search_matcher::SearchPattern::new("(", SearchMode::Regex)
            .err()
            .expect("an unclosed group is invalid")
            .to_string();
        assert!(real.lines().count() > 1, "{real}");
        for (message, expected) in [
            (real.as_str(), "unclosed group"),
            ("single line", "single line"),
            ("\n \n", ""),
        ] {
            let mut state = Compact::new();
            state.configure_search(SearchMode::Regex, true);
            state.reset("valid".into(), true, false);
            let tag = command(&mut state);
            state.result(
                tag,
                Err(clipmonger_ipc::proto::IpcError::new(
                    "invalid_regex",
                    message.into(),
                )),
            );
            assert_eq!(state.regex_error.as_deref(), Some(expected));
            assert!(!state.search_status().unwrap().contains('\n'));
            assert!(state.command().is_none());
            assert_eq!(state.all_results(), &[] as &[CompactRow]);
        }
    }

    #[test]
    fn fallback_respects_mode_setting_and_completion() {
        for mode in [
            SearchMode::Substring,
            SearchMode::Words,
            SearchMode::Fuzzy,
            SearchMode::Regex,
        ] {
            for enabled in [false, true] {
                let mut state = Compact::new();
                state.configure_search(mode, enabled);
                state.reset("srt".into(), true, false);
                assert!(!state.needs_fuzzy_fallback());
                let tag = command(&mut state);
                state.result(tag.clone(), Ok(reply(&tag, None, vec![])));
                assert_eq!(
                    state.needs_fuzzy_fallback(),
                    enabled && matches!(mode, SearchMode::Substring | SearchMode::Words)
                );
            }
        }
        let mut state = Compact::new();
        state.reset("srt".into(), true, false);
        let tag = command(&mut state);
        state.result(tag.clone(), Ok(reply(&tag, None, vec![row()])));
        assert!(
            !state.needs_fuzzy_fallback(),
            "a history match prevents fallback"
        );
        state.mark_fuzzy_fallback();
        state.reset("other".into(), true, false);
        assert!(
            state.search_status().is_none(),
            "editing clears the fallback message"
        );
    }

    #[test]
    fn fallback_waits_for_no_history_and_no_permanents() {
        use clipmonger_core::search_matcher::SearchMode;
        for permanent_match in [false, true] {
            let mut state = Compact::new();
            state.configure_search(SearchMode::Substring, true);
            state.reset("srt".into(), true, false);
            if permanent_match {
                state.seed_results(vec![permanent()]);
            }
            let tag = command(&mut state);
            state.result(tag.clone(), Ok(reply(&tag, None, vec![])));
            assert_eq!(state.needs_fuzzy_fallback(), !permanent_match);
        }
        let mut state = Compact::new();
        state.configure_search(SearchMode::Fuzzy, true);
        state.reset("srt".into(), true, false);
        state.mark_fuzzy_fallback();
        let tag = command(&mut state);
        state.result(tag.clone(), Ok(reply(&tag, None, vec![row()])));
        assert_eq!(
            state.search_status().as_deref(),
            Some("No exact matches — showing fuzzy matches")
        );
    }

    #[test]
    fn ranking_preserves_permanent_first_ties_and_search_pin_rules() {
        let mut state = Compact::new();
        state.reset("short".into(), true, false);
        let mut first_permanent = permanent();
        first_permanent.id = uuid::Uuid::from_u128(20);
        first_permanent.match_tier = 2;
        let mut prefix_permanent = permanent();
        prefix_permanent.id = uuid::Uuid::from_u128(21);
        state.seed_results(vec![first_permanent, prefix_permanent]);
        let first = command(&mut state);
        let hit = |n: u128, tier, pinned| {
            let mut value = row();
            value["id"] = json!(uuid::Uuid::from_u128(n));
            value["match_tier"] = json!(tier);
            value["pinned"] = json!(pinned);
            value
        };
        assert!(state
            .result(
                first.clone(),
                Ok(reply(
                    &first,
                    Some("next"),
                    vec![hit(10, 2, true), hit(9, 1, false)]
                ))
            )
            .0
            .is_none());
        let next = command(&mut state);
        let rows = state
            .result(
                next.clone(),
                Ok(reply(
                    &next,
                    None,
                    vec![hit(8, 0, false), hit(7, 1, false), hit(6, 2, false)],
                )),
            )
            .0
            .unwrap();
        assert_eq!(
            rows.iter().map(|row| row.id.as_u128()).collect::<Vec<_>>(),
            vec![21, 20, 8, 9, 7, 10, 6]
        );
    }

    #[test]
    fn completed_results_rank_stably_before_the_first_display() {
        let mut state = Compact::new();
        state.reset("short".into(), true, false);
        let first = command(&mut state);
        let mut interior = row();
        interior["match_tier"] = json!(2);
        assert!(state
            .result(
                first.clone(),
                Ok(reply(&first, Some("next"), vec![interior]))
            )
            .0
            .is_none());
        let second = command(&mut state);
        let mut prefix = row();
        prefix["id"] = json!("00000000-0000-0000-0000-000000000002");
        prefix["match_tier"] = json!(0);
        let rows = state
            .result(second.clone(), Ok(reply(&second, None, vec![prefix])))
            .0
            .unwrap();
        assert_eq!(rows[0].id.as_u128(), 2);
        assert_eq!(rows[1].id.as_u128(), 1);
    }

    #[test]
    fn obsolete_begin_is_cancelled_and_latest_query_is_coalesced() {
        let mut state = Compact::new();
        state.reset("old".into(), true, false);
        let old = command(&mut state);
        state.reset("intermediate".into(), true, false);
        state.reset("new".into(), true, false);
        assert!(state.command().is_none());
        let (rows, cancel) =
            state.result(old.clone(), Ok(reply(&old, Some("old-token"), vec![row()])));
        assert!(rows.is_none());
        assert!(
            matches!(cancel, Some(UiCmd::CancelCompactHistory(p)) if p.cursor == "old-token" && p.query == "old")
        );
        let new = command(&mut state);
        assert_eq!(new.params.query, "new");
        let (rows, _) = state.result(new.clone(), Ok(reply(&new, None, vec![row()])));
        assert_eq!(rows.unwrap()[0].preview, "short");
        assert!(state.done);
    }
    #[test]
    fn sparse_progress_pages_and_restore_drop_old_errors() {
        let mut state = Compact::new();
        state.reset(String::new(), true, false);
        let first = command(&mut state);
        assert!(state
            .result(first.clone(), Ok(reply(&first, Some("cursor"), vec![])))
            .0
            .is_none());
        assert!(state.loading);
        let progress = command(&mut state);
        assert_eq!(progress.params.cursor.as_deref(), Some("cursor"));
        let (rows, _) = state.result(
            progress.clone(),
            Ok(reply(&progress, Some("cursor"), vec![row()])),
        );
        assert_eq!(rows.unwrap().len(), 1);
        state.next_page();
        let page = command(&mut state);
        assert_eq!(page.page, 1);
        assert!(matches!(
            state.reset(String::new(), true, true),
            Some(UiCmd::CancelCompactHistory(_))
        ));
        let error = clipmonger_ipc::proto::IpcError::new("unavailable", "late".into());
        assert!(state.result(page, Err(error)).0.is_none());
        assert!(!state.error);
        let fresh = command(&mut state);
        assert_eq!(fresh.page, 0);
        assert_eq!(fresh.params.cursor, None);
        assert_ne!(fresh.restore_epoch, progress.restore_epoch);
    }
    fn numbered(n: u128) -> serde_json::Value {
        json!({"id":uuid::Uuid::from_u128(n),"pinned":false,"last_used_ms":1,"preview":format!("hit {n}"),"preview_truncated":false,"kind":"text","thumbnail_hash":null})
    }
    fn permanent() -> CompactRow {
        CompactRow {
            match_tier: 0,
            id: uuid::Uuid::from_u128(1000),
            pinned: false,
            preview: "Permanent hit".into(),
            preview_truncated: false,
            kind: clipmonger_core::store::CompactKind::Text,
            thumbnail_hash: None,
            title: None,
            last_used_ms: 0,
            facts: clipmonger_core::store::ClipFacts::default(),
            group: Some("Group".into()),
        }
    }
    #[test]
    fn search_collects_every_scan_step_and_pages_the_matches() {
        let mut state = Compact::new();
        state.reset("logo".into(), true, false);
        state.seed_results(vec![permanent()]);
        // Sparse steps show nothing until the scan is complete.
        for range in [1..=1, 2..=2, 3..=40] {
            let tag = command(&mut state);
            let rows = range.clone().map(numbered).collect();
            let (shown, _) = state.result(tag.clone(), Ok(reply(&tag, Some("cursor"), rows)));
            assert!(shown.is_none());
            assert!(state.loading);
        }
        let tag = command(&mut state);
        let (shown, _) = state.result(tag.clone(), Ok(reply(&tag, None, vec![numbered(41)])));
        let shown = shown.expect("first page");
        assert_eq!(shown.len(), RESULT_PAGE_ROWS);
        assert_eq!(shown[0].preview, "Permanent hit");
        assert_eq!(state.results_total(), Some(42));
        assert_eq!(state.result_page(), (1, 2));
        let second = state.turn_results(1).expect("second page");
        assert_eq!(second.len(), 10);
        assert_eq!(second[9].preview, "hit 41");
        assert!(state.turn_results(2).is_none());
        assert_eq!(state.turn_results(0).expect("back")[1].preview, "hit 1");
    }
}

#[cfg(test)]
mod app_bridge_test {
    use crate::app::{AppParts, PopupApp};
    use crate::ipc_bridge::{Bridge, Transport};
    use crate::runner::{App, WindowKind};
    use clipmonger_ipc::proto::IpcError;
    use serde_json::{json, Value};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    struct Fixture;
    impl Transport for Fixture {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
            Ok(match method {
                "history.compact" => {
                    json!({"owner":params["owner"],"generation":params["generation"],"rows":[{"id":"00000000-0000-0000-0000-000000000001","pinned":false,"last_used_ms":1,"preview":"compact hit","preview_truncated":false,"kind":"text","thumbnail_hash":null}],"cursor":null,"done":true,"bytes_read":1,"candidates":1})
                }
                "history.list" => {
                    assert_eq!(params["limit"], 1);
                    json!({"clips":[{"id":"00000000-0000-0000-0000-000000000001","created_ms":1,"source_os":"test","preview":"compact hit","formats":["text/plain"],"content_hash":"af63dc4c8601ec8c","rev":{"wall_ms":1,"dev":"test"}}]})
                }
                _ => json!({}),
            })
        }
    }
    #[test]
    fn popup_consumes_compact_reply_from_real_bridge() {
        let (wake_tx, wake_rx) = mpsc::channel();
        let wake = Arc::new(move || {
            let _ = wake_tx.send(());
        });
        let (cmds, _push, events) = Bridge::spawn_shared_with_wake(Box::new(Fixture), wake);
        let mut app = PopupApp::new(AppParts {
            profile: "fixture".into(),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: true,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        })
        .with_tabs_layout();
        let ctx = egui::Context::default();
        let end = Instant::now() + Duration::from_secs(3);
        while app.vm().current().is_none() {
            wake_rx
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .expect("bridge reply");
            let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| {
                app.logic(ctx, WindowKind::Popup);
            });
        }
        assert_eq!(app.vm().compact_rows().unwrap()[0].preview, "compact hit");
        assert_eq!(app.vm().current().unwrap().id, uuid::Uuid::from_u128(1));
    }
}
