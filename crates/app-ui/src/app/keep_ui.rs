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
        /// The clips that were listed below it on its page.
        below: Vec<Uuid>,
        page: u64,
        row: usize,
    },
}

impl PopupApp {
    /// List the history again for news of the daemon, keeping the selection.
    pub(super) fn refresh_keeping_place(&mut self) {
        // News that overtakes the rows of earlier news finds an empty list:
        // the place remembered then still holds.
        let kept = self.kept.take().or_else(|| self.current_place());
        self.feed(crate::shell::Event::Refresh);
        self.kept = kept;
    }

    fn current_place(&self) -> Option<Kept> {
        if self.sets_layout {
            return self.sets.place().map(Kept::Sets);
        }
        let rows = self.vm.compact_rows()?;
        let row = self.vm.selected;
        Some(Kept::Page {
            id: rows.get(row)?.id,
            below: rows[row + 1..].iter().map(|row| row.id).collect(),
            page: self.compact.page_index(),
            row,
        })
    }

    /// The user has moved: rows still to come must not move the selection.
    pub(super) fn drop_place(&mut self) {
        // A later history page still being read was not asked for by the
        // user: show the first one instead of it.
        if matches!(self.kept.take(), Some(Kept::Page { .. }))
            && !self.compact.searching()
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
                page,
                row,
            }) => {
                if self.compact.searching() {
                    self.return_to_result(id, page, row);
                    return;
                }
                let rows = self.vm.compact_rows().unwrap_or_default();
                let at = |id: Uuid| rows.iter().position(|row| row.id == id);
                let last = rows.len().saturating_sub(1);
                let now = self.compact.page_index();
                // History keeps its order, so a clip from below it shows
                // that it is gone, and is its neighbour.
                let found = at(id).or_else(|| below.iter().find_map(|&id| at(id)));
                if let Some(found) = found {
                    self.vm.selected = found;
                } else if now <= page && !self.compact.done {
                    self.kept = Some(Kept::Page {
                        id,
                        below,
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
        }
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
