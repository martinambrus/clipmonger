//! The `sets` popup layout (as in `ArsClip`): pinned clips on top, the
//! history in clip sets of `per_set` clips of which exactly one is open,
//! then each permanent group as a collapsible section, at most one open.
//! A search shows its matches in clip sets of their own.
//!
//! Pure state: the rows come from the compact scan (pinned rows first), the
//! groups from the permanent clips. Selection is kept by identity, so rows
//! that arrive later do not move it.

use uuid::Uuid;

use crate::popup::CompactRow;

/// One line of the list, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// A pinned clip: index into the rows.
    Pinned(usize),
    /// The header of clip set `n` (zero-based).
    SetHeader(usize),
    /// A clip of the open set: index into the rows.
    Clip(usize),
    /// The open set's clips are still loading.
    Loading,
    /// The line between the history and the permanent groups.
    Separator,
    /// The header of permanent group `n`.
    GroupHeader(usize),
    /// Permanent clip `clip` of group `group`.
    Permanent { group: usize, clip: usize },
}

impl Item {
    /// Whether the keyboard can select this line.
    #[must_use]
    pub fn selectable(self) -> bool {
        !matches!(self, Self::Loading | Self::Separator)
    }
}

/// What activating (Enter, a click) the selected line asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// Nothing to do, or a header was opened or closed.
    None,
    /// Paste this history clip.
    Paste(Uuid),
    /// Run this permanent clip.
    Permanent(Uuid),
}

/// A permanent group: its name and its clips (id, name).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub clips: Vec<(Uuid, String)>,
}

/// Selection by identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Row(Uuid),
    SetHeader(usize),
    GroupHeader(usize),
    Permanent(Uuid),
}

/// Where the selection was, to return to it after the rows are read again.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    key: Key,
    /// The selected clip's row, when a clip is selected.
    row: usize,
    open_set: usize,
}

/// The `sets` layout state.
#[derive(Debug)]
pub struct ClipSets {
    rows: Vec<CompactRow>,
    /// Leading rows that are pinned (zero in a search).
    pinned: usize,
    /// Clips the history holds besides the pinned ones, when known.
    total: Option<usize>,
    /// More rows can still be loaded.
    more: bool,
    per_set: usize,
    open_set: usize,
    groups: Vec<Group>,
    open_group: Option<usize>,
    searching: bool,
    selected: Option<Key>,
}

impl Default for ClipSets {
    fn default() -> Self {
        Self::new(15)
    }
}

impl ClipSets {
    /// An empty layout with `per_set` clips per set (kept within 5 to 45).
    #[must_use]
    pub fn new(per_set: usize) -> Self {
        Self {
            rows: Vec::new(),
            pinned: 0,
            total: None,
            more: true,
            per_set: per_set.clamp(5, 45),
            open_set: 0,
            groups: Vec::new(),
            open_group: None,
            searching: false,
            selected: None,
        }
    }

    /// Start over for a new scan: history (`searching` false) or a search.
    /// The first set opens and the selection goes to its first clip.
    pub fn reset(&mut self, searching: bool) {
        self.rows.clear();
        self.pinned = 0;
        self.total = None;
        self.more = true;
        self.open_set = 0;
        self.searching = searching;
        self.selected = None;
    }

    /// Drop every clip and group: the history was locked.
    pub fn forget(&mut self) {
        self.reset(false);
        self.groups.clear();
        self.open_group = None;
    }

    /// Change the set size; the first set opens again.
    pub fn set_per_set(&mut self, per_set: usize) {
        let per_set = per_set.clamp(5, 45);
        if per_set != self.per_set {
            self.per_set = per_set;
            self.open_set = 0;
            self.selected = None;
        }
    }

    #[must_use]
    pub fn per_set(&self) -> usize {
        self.per_set
    }

    /// The pinned clips listed on top.
    #[must_use]
    pub fn pinned_count(&self) -> usize {
        self.pinned
    }

    #[must_use]
    pub fn searching(&self) -> bool {
        self.searching
    }

    /// Add rows from the scan. In history the pinned rows come first; a
    /// pinned row after an unpinned one is treated as an ordinary clip.
    pub fn extend(&mut self, rows: Vec<CompactRow>, more: bool) {
        for row in rows {
            if !self.searching && row.pinned && self.pinned == self.rows.len() {
                self.pinned += 1;
            }
            self.rows.push(row);
        }
        self.more = more;
    }

    /// The number of history clips that are not pinned, as the scan's first
    /// step reports it.
    pub fn set_total(&mut self, total: Option<usize>) {
        self.total = total;
    }

    /// Replace the permanent groups; an open group stays open by name.
    pub fn set_groups(&mut self, groups: Vec<Group>) {
        let open_name = self
            .open_group
            .and_then(|g| self.groups.get(g))
            .map(|g| g.name.clone());
        self.open_group =
            open_name.and_then(|name| groups.iter().position(|group| group.name == name));
        self.groups = groups;
    }

    #[must_use]
    pub fn rows(&self) -> &[CompactRow] {
        &self.rows
    }

    #[must_use]
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// Rows of the history (or the matches) that are not pinned.
    fn loose(&self) -> usize {
        self.rows.len() - self.pinned
    }

    /// The number of clip sets.
    #[must_use]
    pub fn set_count(&self) -> usize {
        let known = self.total.map_or(0, |total| total.max(self.loose()));
        let loaded = self.loose();
        let mut clips = known.max(loaded);
        if self.total.is_none() && self.more && loaded.is_multiple_of(self.per_set) {
            // Unknown size with more to come: offer the next set.
            clips += 1;
        }
        clips.div_ceil(self.per_set)
    }

    /// One-based first and last clip number of set `n`, as its header
    /// shows them.
    #[must_use]
    pub fn set_range(&self, n: usize) -> (usize, usize) {
        let first = n * self.per_set + 1;
        (first, first + self.per_set - 1)
    }

    #[must_use]
    pub fn open_set(&self) -> usize {
        self.open_set
    }

    #[must_use]
    pub fn open_group(&self) -> Option<usize> {
        self.open_group
    }

    /// How many rows must be loaded to fill the open set (pinned included);
    /// `None` when that is already done or nothing more can come.
    #[must_use]
    pub fn rows_wanted(&self) -> Option<usize> {
        let wanted = self.pinned + (self.open_set + 1) * self.per_set;
        (self.more && self.rows.len() < wanted).then_some(wanted)
    }

    /// The lines, top to bottom.
    #[must_use]
    pub fn items(&self) -> Vec<Item> {
        let mut items: Vec<Item> = (0..self.pinned).map(Item::Pinned).collect();
        let sets = self.set_count();
        if self.pinned > 0 && sets > 0 {
            items.push(Item::Separator);
        }
        for set in 0..sets {
            items.push(Item::SetHeader(set));
            if set != self.open_set {
                continue;
            }
            let start = self.pinned + set * self.per_set;
            let end = (start + self.per_set).min(self.rows.len());
            items.extend((start..end).map(Item::Clip));
            if end < start + self.per_set && self.more {
                items.push(Item::Loading);
            }
        }
        if !self.searching && !self.groups.is_empty() {
            if !items.is_empty() {
                items.push(Item::Separator);
            }
            for (group, entry) in self.groups.iter().enumerate() {
                items.push(Item::GroupHeader(group));
                if self.open_group == Some(group) {
                    items
                        .extend((0..entry.clips.len()).map(|clip| Item::Permanent { group, clip }));
                }
            }
        }
        items
    }

    fn key_of(&self, item: Item) -> Option<Key> {
        match item {
            Item::Pinned(row) | Item::Clip(row) => self.rows.get(row).map(|r| Key::Row(r.id)),
            Item::SetHeader(set) => Some(Key::SetHeader(set)),
            Item::GroupHeader(group) => Some(Key::GroupHeader(group)),
            Item::Permanent { group, clip } => self
                .groups
                .get(group)
                .and_then(|g| g.clips.get(clip))
                .map(|(id, _)| Key::Permanent(*id)),
            Item::Loading | Item::Separator => None,
        }
    }

    /// Index of the selected line in `items`: the remembered line, else
    /// the first clip of the open set, else the first selectable line.
    #[must_use]
    pub fn selected_index(&self, items: &[Item]) -> Option<usize> {
        if let Some(key) = self.selected {
            if let Some(index) = items.iter().position(|i| self.key_of(*i) == Some(key)) {
                return Some(index);
            }
        }
        items
            .iter()
            .position(|item| matches!(item, Item::Clip(_)))
            .or_else(|| items.iter().position(|item| item.selectable()))
    }

    /// The selected line.
    #[must_use]
    pub fn selected(&self) -> Option<Item> {
        let items = self.items();
        self.selected_index(&items).map(|index| items[index])
    }

    /// The selection to keep over a new scan; `None` when there is nothing
    /// the next scan would not select by itself.
    #[must_use]
    pub fn place(&self) -> Option<Place> {
        let item = self.selected()?;
        let row = match item {
            Item::Pinned(row) | Item::Clip(row) => row,
            _ => {
                self.selected?;
                0
            }
        };
        Some(Place {
            key: self.key_of(item)?,
            row,
            open_set: self.open_set,
        })
    }

    /// Return to `place` with the rows of the new scan loaded so far. `false`
    /// while its clip may still come with more of them. A clip that is gone
    /// gives way to the row now in its position.
    pub fn return_to(&mut self, place: Place) -> bool {
        let last_set = self.set_count().saturating_sub(1);
        let open_set = place.open_set.min(last_set);
        let Key::Row(id) = place.key else {
            self.open_set = open_set;
            self.selected = Some(place.key);
            return true;
        };
        let found = self.rows.iter().position(|row| row.id == id);
        // New clips push it down: look up to one set past its old row.
        if found.is_none() && self.more && self.rows.len() < place.row + self.per_set {
            return false;
        }
        let index = found.or_else(|| Some(place.row.min(self.rows.len().checked_sub(1)?)));
        if let Some(index) = index {
            self.selected = Some(Key::Row(self.rows[index].id));
            self.open_set = index
                .checked_sub(self.pinned)
                .map_or(open_set, |loose| loose / self.per_set);
        }
        true
    }

    /// Select line `index` of `items`.
    pub fn select(&mut self, items: &[Item], index: usize) {
        if let Some(item) = items.get(index).copied().filter(|i| i.selectable()) {
            self.selected = self.key_of(item);
        }
    }

    /// Move the selection `delta` selectable lines (negative is up),
    /// stopping at the ends.
    pub fn move_by(&mut self, delta: isize) {
        let items = self.items();
        let selectable: Vec<usize> = (0..items.len())
            .filter(|&index| items[index].selectable())
            .collect();
        let Some(last) = selectable.len().checked_sub(1) else {
            return;
        };
        let current = self
            .selected_index(&items)
            .and_then(|index| selectable.iter().position(|&s| s == index))
            .unwrap_or(0);
        let target = current.saturating_add_signed(delta).min(last);
        // Naming the only line there is, a header while the clips load,
        // would keep the selection on it when they arrive.
        if target == current {
            return;
        }
        self.select(&items, selectable[target]);
    }

    /// Select the first or the last selectable line.
    pub fn select_end(&mut self, last: bool) {
        let items = self.items();
        let index = if last {
            items.iter().rposition(|item| item.selectable())
        } else {
            items.iter().position(|item| item.selectable())
        };
        if let Some(index) = index {
            self.select(&items, index);
        }
    }

    /// Open clip set `set` (the others close) and select its first clip, or
    /// its header while its clips load.
    pub fn open_set_at(&mut self, set: usize) {
        if set >= self.set_count() {
            return;
        }
        self.open_set = set;
        let first = self.pinned + set * self.per_set;
        self.selected = Some(
            self.rows
                .get(first)
                .map_or(Key::SetHeader(set), |row| Key::Row(row.id)),
        );
    }

    /// Open the next (`forward`) or previous clip set.
    pub fn turn_set(&mut self, forward: bool) {
        let set = if forward {
            self.open_set.saturating_add(1)
        } else {
            match self.open_set.checked_sub(1) {
                Some(set) => set,
                None => return,
            }
        };
        self.open_set_at(set);
    }

    /// Open or close permanent group `group`; opening closes the others.
    pub fn toggle_group(&mut self, group: usize) {
        if group < self.groups.len() {
            self.open_group = (self.open_group != Some(group)).then_some(group);
            self.selected = Some(Key::GroupHeader(group));
        }
    }

    /// Open the permanent group `name` with its first clip selected, or
    /// close the open one for `None`. `false` when there is no such group.
    pub fn show_group(&mut self, name: Option<&str>) -> bool {
        let Some(name) = name else {
            self.open_group = None;
            self.selected = None;
            return true;
        };
        let Some(group) = self.groups.iter().position(|group| group.name == name) else {
            return false;
        };
        self.open_group = Some(group);
        self.selected = Some(match self.groups[group].clips.first() {
            Some((id, _)) => Key::Permanent(*id),
            None => Key::GroupHeader(group),
        });
        true
    }

    /// Activate line `index` of `items`: open a set or a group, or ask to
    /// paste or run a clip.
    pub fn activate(&mut self, items: &[Item], index: usize) -> Activation {
        let Some(item) = items.get(index).copied() else {
            return Activation::None;
        };
        self.select(items, index);
        match item {
            Item::Pinned(row) | Item::Clip(row) => self
                .rows
                .get(row)
                .map_or(Activation::None, |r| Activation::Paste(r.id)),
            Item::SetHeader(set) => {
                if set != self.open_set {
                    self.open_set = set;
                }
                self.selected = Some(Key::SetHeader(set));
                Activation::None
            }
            Item::GroupHeader(group) => {
                self.toggle_group(group);
                Activation::None
            }
            Item::Permanent { group, clip } => self
                .groups
                .get(group)
                .and_then(|g| g.clips.get(clip))
                .map_or(Activation::None, |(id, _)| Activation::Permanent(*id)),
            Item::Loading | Item::Separator => Activation::None,
        }
    }

    /// Activate the selected line.
    pub fn activate_selected(&mut self) -> Activation {
        let items = self.items();
        match self.selected_index(&items) {
            Some(index) => self.activate(&items, index),
            None => Activation::None,
        }
    }

    /// Hotkey cycling: move to the next clip, opening the next set past the
    /// end of the open one; headers are passed over. On a permanent clip it
    /// walks that group and stops at its end.
    pub fn next_clip(&mut self) {
        let items = self.items();
        let start = self.selected_index(&items).map_or(0, |index| index + 1);
        if let Some(Item::Permanent { group, .. }) = self.selected() {
            if matches!(items.get(start), Some(Item::Permanent { group: next, .. }) if *next == group)
            {
                self.select(&items, start);
            }
            return;
        }
        if let Some(index) = (start..items.len())
            .find(|&index| matches!(items[index], Item::Pinned(_) | Item::Clip(_)))
        {
            self.select(&items, index);
            return;
        }
        let in_history = self.selected_index(&items).is_some_and(|index| {
            matches!(
                items[index],
                Item::Pinned(_) | Item::Clip(_) | Item::SetHeader(_)
            )
        });
        if in_history {
            self.turn_set(true);
        }
    }

    /// The history clip the selection is on.
    #[must_use]
    pub fn selected_clip(&self) -> Option<Uuid> {
        match self.selected()? {
            Item::Pinned(row) | Item::Clip(row) => self.rows.get(row).map(|r| r.id),
            _ => None,
        }
    }

    /// Mark a clip pinned or not in place (the next refresh reorders).
    pub fn apply_pin(&mut self, id: Uuid, pinned: bool) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.pinned = pinned;
        }
    }

    /// Drop a deleted clip; the selection moves to the next line.
    pub fn remove(&mut self, id: Uuid) {
        let Some(index) = self.rows.iter().position(|row| row.id == id) else {
            return;
        };
        let items = self.items();
        let next = self.selected_index(&items).and_then(|selected| {
            (selected
                == items
                    .iter()
                    .position(|i| self.key_of(*i) == Some(Key::Row(id)))?)
            .then(|| {
                items[selected + 1..]
                    .iter()
                    .chain(items[..selected].iter().rev())
                    .find_map(|item| self.key_of(*item).filter(|key| *key != Key::Row(id)))
            })
            .flatten()
        });
        let loose = index >= self.pinned;
        if !loose {
            self.pinned -= 1;
        }
        self.rows.remove(index);
        if let Some(total) = self.total.as_mut() {
            if loose {
                *total = total.saturating_sub(1);
            }
        }
        if next.is_some() {
            self.selected = next;
        }
        self.open_set = self.open_set.min(self.set_count().saturating_sub(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipmonger_core::store::CompactKind;

    fn row(n: u128, pinned: bool) -> CompactRow {
        CompactRow {
            match_tier: 0,
            id: Uuid::from_u128(n),
            pinned,
            preview: format!("clip {n}"),
            preview_truncated: false,
            kind: CompactKind::Text,
            thumbnail_hash: None,
            title: None,
            last_used_ms: 0,
            facts: clipmonger_core::store::ClipFacts::default(),
            group: None,
        }
    }

    /// Two pinned rows, then `loose` ordinary ones (ids 101..).
    fn history(loose: u128, more: bool) -> ClipSets {
        let mut sets = ClipSets::new(5);
        sets.reset(false);
        let mut rows = vec![row(1, true), row(2, true)];
        rows.extend((0..loose).map(|n| row(101 + n, false)));
        sets.extend(rows, more);
        sets
    }

    #[test]
    fn pinned_on_top_then_one_open_set_then_closed_headers() {
        let mut sets = history(12, false);
        sets.set_total(Some(12));
        let items = sets.items();
        assert_eq!(
            &items[..4],
            &[
                Item::Pinned(0),
                Item::Pinned(1),
                Item::Separator,
                Item::SetHeader(0)
            ]
        );
        assert_eq!(
            &items[4..9],
            &(2..7).map(Item::Clip).collect::<Vec<_>>()[..]
        );
        assert_eq!(&items[9..], &[Item::SetHeader(1), Item::SetHeader(2)]);
        assert_eq!(sets.set_range(2), (11, 15));
        assert_eq!(
            sets.selected_clip(),
            Some(Uuid::from_u128(101)),
            "the newest clip starts selected, not a pinned one"
        );
    }

    #[test]
    fn down_while_the_first_set_loads_leaves_the_newest_clip_selected() {
        let mut sets = ClipSets::new(5);
        sets.reset(false);
        sets.move_by(1);
        sets.extend(vec![row(101, false), row(102, false)], false);
        assert_eq!(sets.selected_clip(), Some(Uuid::from_u128(101)));
    }

    #[test]
    fn headers_follow_the_total_and_a_set_loads_when_opened() {
        let mut sets = history(5, true);
        sets.set_total(Some(23));
        assert_eq!(sets.set_count(), 5);
        assert_eq!(sets.rows_wanted(), None, "set 1 is full");
        sets.open_set_at(3);
        assert_eq!(sets.rows_wanted(), Some(2 + 20));
        assert!(sets.items().contains(&Item::Loading));
        assert_eq!(
            sets.selected(),
            Some(Item::SetHeader(3)),
            "header while loading"
        );
        sets.extend((106..123).map(|n| row(n, false)).collect(), true);
        assert_eq!(sets.rows_wanted(), None);
        assert_eq!(sets.selected(), Some(Item::SetHeader(3)));
    }

    #[test]
    fn without_a_total_the_next_set_is_offered_while_more_can_come() {
        let sets = history(5, true);
        assert_eq!(sets.set_count(), 2);
        let done = history(5, false);
        assert_eq!(done.set_count(), 1);
    }

    #[test]
    fn opening_a_set_closes_the_other_and_keys_walk_headers() {
        let mut sets = history(12, false);
        sets.set_total(Some(12));
        sets.move_by(5);
        assert_eq!(sets.selected(), Some(Item::SetHeader(1)));
        assert_eq!(sets.activate_selected(), Activation::None);
        let items = sets.items();
        assert!(items.contains(&Item::Clip(7)));
        assert!(!items.contains(&Item::Clip(2)), "set 1 closed");
        sets.turn_set(false);
        assert_eq!(sets.open_set(), 0);
        assert_eq!(sets.selected_clip(), Some(Uuid::from_u128(101)));
        sets.turn_set(false);
        assert_eq!(sets.open_set(), 0, "no set before the first");
    }

    #[test]
    fn permanent_groups_sit_below_and_open_one_at_a_time() {
        let mut sets = history(3, false);
        sets.set_groups(vec![
            Group {
                name: "Work".into(),
                clips: vec![(Uuid::from_u128(900), "Sig".into())],
            },
            Group {
                name: "Home".into(),
                clips: vec![(Uuid::from_u128(901), "Addr".into())],
            },
        ]);
        let items = sets.items();
        let separator = items.iter().rposition(|i| *i == Item::Separator).unwrap();
        assert_eq!(
            &items[separator + 1..],
            &[Item::GroupHeader(0), Item::GroupHeader(1)]
        );
        sets.toggle_group(0);
        sets.toggle_group(1);
        let items = sets.items();
        assert!(items.contains(&Item::Permanent { group: 1, clip: 0 }));
        assert!(!items.contains(&Item::Permanent { group: 0, clip: 0 }));
        sets.select_end(true);
        assert_eq!(
            sets.activate_selected(),
            Activation::Permanent(Uuid::from_u128(901))
        );
        sets.toggle_group(1);
        assert_eq!(sets.open_group(), None, "an open group closes again");
    }

    #[test]
    fn hotkey_cycling_passes_headers_and_opens_the_next_set() {
        let mut sets = history(7, false);
        sets.set_total(Some(7));
        for _ in 0..4 {
            sets.next_clip();
        }
        assert_eq!(sets.selected_clip(), Some(Uuid::from_u128(105)));
        sets.next_clip();
        assert_eq!(sets.open_set(), 1);
        assert_eq!(sets.selected_clip(), Some(Uuid::from_u128(106)));
    }

    #[test]
    fn hotkey_cycling_walks_an_opened_permanent_group() {
        // AutoSwitch opens the popup on a group, with its first clip selected.
        let mut sets = history(7, false);
        let clips = |from: u128| (from..from + 3).map(|n| (Uuid::from_u128(n), format!("{n}")));
        sets.set_groups(vec![
            Group {
                name: "Work".into(),
                clips: clips(900).collect(),
            },
            Group {
                name: "Home".into(),
                clips: clips(950).collect(),
            },
        ]);
        assert!(sets.show_group(Some("Work")));
        let on = |sets: &ClipSets| match sets.selected() {
            Some(Item::Permanent { group, clip }) => (group, clip),
            other => panic!("a permanent clip, not {other:?}"),
        };
        for expected in [1, 2, 2] {
            sets.next_clip();
            assert_eq!(on(&sets), (0, expected));
        }
    }

    #[test]
    fn a_search_puts_every_match_in_sets_and_hides_groups() {
        let mut sets = ClipSets::new(5);
        sets.set_groups(vec![Group {
            name: "Work".into(),
            clips: Vec::new(),
        }]);
        sets.reset(true);
        sets.extend(vec![row(1, true), row(2, false)], false);
        assert_eq!(
            sets.items(),
            vec![Item::SetHeader(0), Item::Clip(0), Item::Clip(1)],
            "a pinned match is an ordinary result"
        );
    }

    #[test]
    fn deleting_the_selected_clip_selects_the_next() {
        let mut sets = history(3, false);
        sets.set_total(Some(3));
        sets.remove(Uuid::from_u128(101));
        assert_eq!(sets.selected_clip(), Some(Uuid::from_u128(102)));
        sets.remove(Uuid::from_u128(1));
        assert_eq!(sets.items()[0], Item::Pinned(0));
        assert_eq!(sets.set_count(), 1);
    }
}
