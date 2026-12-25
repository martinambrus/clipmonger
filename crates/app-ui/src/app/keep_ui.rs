//! Keeping the selection while the daemon's news lists the history again.

use uuid::Uuid;

use crate::clip_sets::Place;

use super::PopupApp;

/// The selection to return to once the new rows are there.
pub(super) enum Kept {
    Sets(Place),
    /// A row of a history or result page of the `tabs` layout.
    Page {
        id: Uuid,
        /// The clips that were listed below it on its page, each with when
        /// it was last used.
        below: Vec<(Uuid, i64)>,
        /// The clip listed above it on its page.
        above: Option<Uuid>,
        page: u64,
        row: usize,
    },
    /// The last row of a history page of the `tabs` layout, which is being
    /// read again from the first one.
    LastOf {
        page: u64,
    },
}

/// Where the history list is scrolled to. The toolkit would keep a closed
/// popup's position, and lose it while the rows are read again.
#[derive(Default)]
pub(super) struct ListScroll {
    offset: f32,
    /// Whether the selected row was in view.
    seen: bool,
    hold: Hold,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Hold {
    #[default]
    Free,
    /// A new opening: from the top, then to the selected row.
    Opening,
    /// News of the daemon: the list stays where it is.
    News,
}

/// What the frame being drawn does to the list's position.
#[derive(Default, Clone, Copy)]
pub(super) struct Scrolled {
    /// Where to put the list.
    pub(super) to: Option<f32>,
    /// Whether to bring the selected row into view, if that is to be decided
    /// here.
    pub(super) reveal: Option<bool>,
    pub(super) opening: bool,
    /// The position is the user's own: remember it.
    free: bool,
}

impl ListScroll {
    pub(super) fn open(&mut self) {
        self.hold = Hold::Opening;
    }

    /// The user moves the selection: news no longer holds the list.
    pub(super) fn moved(&mut self) {
        if self.hold == Hold::News {
            self.hold = Hold::Free;
        }
    }

    pub(super) fn record(&mut self, frame: Scrolled, offset: f32, seen: bool) {
        if frame.free {
            self.offset = offset;
            self.seen = seen;
        }
    }
}

impl PopupApp {
    /// The position for this frame. `loose` says whether a row that is not
    /// pinned is there, `empty` whether no row is.
    pub(super) fn scroll_frame(&mut self, loose: bool, empty: bool) -> Scrolled {
        let loading = self.compact.loading;
        match self.list_scroll.hold {
            Hold::Free => Scrolled {
                free: true,
                ..Scrolled::default()
            },
            Hold::Opening => {
                // The newest clip comes after the pinned ones.
                if loose || !loading {
                    self.list_scroll.hold = Hold::Free;
                }
                Scrolled {
                    to: Some(0.0),
                    reveal: Some(true),
                    opening: true,
                    free: false,
                }
            }
            Hold::News => {
                let waiting = self.kept.is_some() || (empty && loading);
                if !waiting {
                    self.list_scroll.hold = Hold::Free;
                }
                Scrolled {
                    to: Some(self.list_scroll.offset),
                    reveal: Some(!waiting && self.list_scroll.seen),
                    opening: false,
                    free: false,
                }
            }
        }
    }

    /// List the history again for news of the daemon, keeping the selection.
    pub(super) fn refresh_keeping_place(&mut self) {
        // News that overtakes the rows of earlier news finds an empty list:
        // the place remembered then still holds.
        let kept = self.kept.take().or_else(|| self.current_place());
        self.feed(crate::shell::Event::Refresh);
        self.kept = kept;
        if self.list_scroll.hold == Hold::Free {
            self.list_scroll.hold = Hold::News;
        }
    }

    fn current_place(&self) -> Option<Kept> {
        if self.sets_layout {
            return self.sets.place().map(Kept::Sets);
        }
        let rows = self.vm.compact_rows()?;
        let row = self.vm.selected;
        let Some(selected) = rows.get(row) else {
            // The page's only clip is gone already: show the page before.
            let page = self.compact.page_index();
            let emptied = rows.is_empty() && !self.compact.loading && !self.compact.searching();
            return (emptied && page > 0).then(|| Kept::LastOf { page: page - 1 });
        };
        Some(Kept::Page {
            id: selected.id,
            below: rows[row + 1..]
                .iter()
                .map(|row| (row.id, row.last_used_ms))
                .collect(),
            above: row.checked_sub(1).map(|row| rows[row].id),
            page: self.compact.page_index(),
            row,
        })
    }

    /// The user has moved: rows still to come must not move the selection.
    pub(super) fn drop_place(&mut self) {
        self.list_scroll.moved();
        // A later history page still being read was not asked for by the
        // user: show the first one instead of it.
        if matches!(
            self.kept.take(),
            Some(Kept::Page { .. } | Kept::LastOf { .. })
        ) && !self.compact.searching()
            && !self.compact.on_first_page()
            && self.compact.loading
        {
            self.reset_compact(false);
        }
    }

    /// Put the selection back now that rows have arrived.
    pub(super) fn return_to_place(&mut self) {
        match self.kept.take() {
            None => {}
            Some(Kept::Sets(place)) => {
                if self.sets.return_to(place) {
                    self.sets_reveal = true;
                } else {
                    self.kept = Some(Kept::Sets(place));
                }
            }
            Some(Kept::Page {
                id,
                below,
                above,
                page,
                row,
            }) => {
                if self.compact.searching() {
                    self.return_to_result(id, page, row);
                    return;
                }
                if self.turned_back() {
                    return;
                }
                let rows = self.vm.compact_rows().unwrap_or_default();
                let at = |id: Uuid| rows.iter().position(|row| row.id == id);
                let last = rows.len().saturating_sub(1);
                let now = self.compact.page_index();
                // History keeps its order, so a clip from below it shows
                // that it is gone, and is its neighbour. One used since has
                // moved to the top and shows nothing.
                let unmoved = |&(id, used): &(Uuid, i64)| {
                    rows.iter()
                        .position(|row| row.id == id && row.last_used_ms == used)
                };
                let found = at(id).or_else(|| below.iter().find_map(unmoved));
                // The last of its page, and nothing above it has moved, as a
                // newer clip would have made it: it was removed.
                let removed_last = below.is_empty()
                    && now == page
                    && above.is_some()
                    && row
                        .checked_sub(1)
                        .and_then(|row| rows.get(row))
                        .map(|row| row.id)
                        == above;
                if let Some(found) = found {
                    self.vm.selected = found;
                } else if removed_last {
                    self.vm.selected = row - 1;
                } else if now <= page && !self.compact.done {
                    self.kept = Some(Kept::Page {
                        id,
                        below,
                        above,
                        page,
                        row,
                    });
                    self.read_next_page();
                } else {
                    self.vm.selected = match now.cmp(&page) {
                        std::cmp::Ordering::Less => last,
                        std::cmp::Ordering::Equal => row.min(last),
                        std::cmp::Ordering::Greater => 0,
                    };
                }
            }
            Some(Kept::LastOf { page }) => {
                if self.turned_back() {
                } else if self.compact.page_index() < page && !self.compact.done {
                    self.kept = Some(Kept::LastOf { page });
                    self.read_next_page();
                } else {
                    let rows = self.vm.compact_rows().unwrap_or_default();
                    self.vm.selected = rows.len().saturating_sub(1);
                }
            }
        }
    }

    /// Whether a later history page has nothing on it, as after its only clip
    /// was removed. History is read forwards only, so the page before it is
    /// reached by listing again.
    fn turned_back(&mut self) -> bool {
        let empty = self.vm.compact_rows().is_none_or(<[_]>::is_empty);
        let page = self.compact.page_index();
        if !(empty && self.compact.done && page > 0) {
            return false;
        }
        self.reset_compact(false);
        self.kept = Some(Kept::LastOf { page: page - 1 });
        true
    }

    /// Every match of a finished search is at hand: turn to the clip's page.
    fn return_to_result(&mut self, id: Uuid, page: u64, row: usize) {
        let results = self.compact.all_results();
        let Some(last) = results.len().checked_sub(1) else {
            return;
        };
        let old = usize::try_from(page)
            .unwrap_or(usize::MAX)
            .saturating_mul(super::compact::RESULT_PAGE_ROWS)
            .saturating_add(row);
        let index = results
            .iter()
            .position(|row| row.id == id)
            .unwrap_or_else(|| old.min(last));
        let page = (index / super::compact::RESULT_PAGE_ROWS) as u64;
        if let Some(rows) = self.compact.turn_results(page) {
            self.vm.set_compact_rows(rows);
            self.vm.selected = index % super::compact::RESULT_PAGE_ROWS;
        }
    }
}
