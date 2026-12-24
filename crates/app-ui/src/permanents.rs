//! Permanents view-model: groups, clips, selection and editor draft.

use clipmonger_core::model::{PermanentClip, PermanentKind};
use clipmonger_ipc::proto::methods::{PermanentCreateParams, PermanentGroupInfo};
use serde_json::Value;
use uuid::Uuid;

use crate::chord;

/// Editor working copy; `hotkey` is `""` when unset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermanentDraft {
    /// Existing clip id, `None` for a new clip.
    pub id: Option<Uuid>,
    /// Group name.
    pub group: String,
    /// Clip name.
    pub name: String,
    /// Chord text, empty for none.
    pub hotkey: String,
    /// Paste body.
    pub body: String,
}

/// Pure permanents state for popup tabs and the config editor.
#[derive(Debug, Clone, Default)]
pub struct PermanentsVm {
    /// All loaded permanents in store order.
    pub permanents: Vec<PermanentClip>,
    /// Index into the non-system group list.
    pub active_group: usize,
    /// Selected row within the active group's visible rows.
    pub selected: usize,
    /// Editor working copy, when editing.
    pub draft: Option<PermanentDraft>,
    /// Clips the service left out of the list: too large for one reply.
    pub oversized: u64,
    /// Clips listed without their body, which must not be saved over.
    pub body_omitted: std::collections::HashSet<Uuid>,
    groups: Vec<PermanentGroupInfo>,
}

impl PermanentsVm {
    /// Build an empty VM.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Non-system groups in store order.
    fn visible_groups(&self) -> Vec<&PermanentGroupInfo> {
        self.groups.iter().filter(|g| !g.system).collect()
    }

    /// All group rows as loaded (including system groups).
    #[must_use]
    pub fn group_infos(&self) -> &[PermanentGroupInfo] {
        &self.groups
    }

    /// Replace permanents from a `permanent.list` reply body.
    pub fn apply_list(&mut self, body: &Value) -> bool {
        let Some(raw) = body.get("permanents") else {
            return false;
        };
        let Ok(list) = serde_json::from_value::<Vec<PermanentClip>>(raw.clone()) else {
            return false;
        };
        self.body_omitted = list
            .iter()
            .zip(raw.as_array().into_iter().flatten())
            .filter(|(_, row)| row["body_omitted"] == true)
            .map(|(clip, _)| clip.id)
            .collect();
        self.permanents = list;
        self.oversized = body.get("oversized").and_then(Value::as_u64).unwrap_or(0);
        self.clamp();
        true
    }

    /// Replace groups from a `permanent.groups` reply body.
    pub fn apply_groups(&mut self, body: &Value) -> bool {
        let Some(raw) = body.get("groups") else {
            return false;
        };
        let Ok(list) = serde_json::from_value::<Vec<PermanentGroupInfo>>(raw.clone()) else {
            return false;
        };
        self.groups = list;
        self.clamp();
        true
    }

    /// Every non-system group with its clips (id, name), for the `sets`
    /// layout; system rows stay hidden.
    #[must_use]
    pub fn clip_groups(&self) -> Vec<crate::clip_sets::Group> {
        self.visible_groups()
            .iter()
            .map(|group| crate::clip_sets::Group {
                name: group.name.clone(),
                clips: self
                    .permanents
                    .iter()
                    .filter(|clip| clip.group == group.name && clip.kind != PermanentKind::System)
                    .map(|clip| (clip.id, clip.name.clone()))
                    .collect(),
            })
            .collect()
    }

    /// Tab labels: non-system group names in store order.
    #[must_use]
    pub fn group_names(&self) -> Vec<String> {
        self.visible_groups()
            .iter()
            .map(|g| g.name.clone())
            .collect()
    }

    /// Indices into `permanents` for the active group, filtered by
    /// query over name and body (case-insensitive). System rows hidden.
    #[must_use]
    pub fn visible(&self, query: &str) -> Vec<usize> {
        let groups = self.visible_groups();
        let Some(active) = groups.get(self.active_group) else {
            return Vec::new();
        };
        let group_name = active.name.clone();
        let system_groups: Vec<&str> = self
            .groups
            .iter()
            .filter(|g| g.system)
            .map(|g| g.name.as_str())
            .collect();
        let q = query.to_lowercase();
        self.permanents
            .iter()
            .enumerate()
            .filter(|(_, clip)| {
                if clip.group != group_name
                    || clip.kind == PermanentKind::System
                    || system_groups.contains(&clip.group.as_str())
                {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                clip.name.to_lowercase().contains(&q) || clip.body.to_lowercase().contains(&q)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Permanents of every user-visible group matching `query` over name and
    /// body (case-insensitive), in store order. System rows stay hidden.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&PermanentClip> {
        let q = query.to_lowercase();
        let hidden: Vec<&str> = self
            .groups
            .iter()
            .filter(|g| g.system)
            .map(|g| g.name.as_str())
            .collect();
        self.permanents
            .iter()
            .filter(|clip| {
                clip.kind != PermanentKind::System
                    && !hidden.contains(&clip.group.as_str())
                    && (clip.name.to_lowercase().contains(&q)
                        || clip.body.to_lowercase().contains(&q))
            })
            .collect()
    }

    /// Search user-visible permanent names and bodies with the history mode.
    #[must_use]
    pub fn search_pattern(
        &self,
        pattern: &clipmonger_core::search_matcher::SearchPattern,
    ) -> Vec<(&PermanentClip, u8)> {
        let hidden: Vec<&str> = self
            .groups
            .iter()
            .filter(|g| g.system)
            .map(|g| g.name.as_str())
            .collect();
        self.permanents
            .iter()
            .filter(|clip| {
                clip.kind != PermanentKind::System && !hidden.contains(&clip.group.as_str())
            })
            .filter_map(|clip| {
                pattern
                    .rank_parts(&[&clip.name, &clip.body])
                    .map(|tier| (clip, tier))
            })
            .collect()
    }

    /// Switch the active group, clamping and resetting selection.
    pub fn select_group(&mut self, n: usize) {
        let len = self.visible_groups().len();
        self.active_group = if len == 0 { 0 } else { n.min(len - 1) };
        self.selected = 0;
    }

    /// Id of the selected visible permanent, if any.
    #[must_use]
    pub fn activate_selected(&self) -> Option<Uuid> {
        self.visible("")
            .get(self.selected)
            .and_then(|index| self.permanents.get(*index))
            .map(|clip| clip.id)
    }

    /// Id of the selected visible permanent for a query, if any.
    #[must_use]
    pub fn selected_id(&self, query: &str) -> Option<Uuid> {
        self.visible(query)
            .get(self.selected)
            .and_then(|index| self.permanents.get(*index))
            .map(|clip| clip.id)
    }

    /// Clamp selection for a query.
    pub fn clamp_for(&mut self, query: &str) {
        let len = self.visible(query).len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len.saturating_sub(1);
        }
    }

    /// Move selection by delta for a query.
    pub fn move_selection(&mut self, delta: isize, query: &str) {
        let len = self.visible(query).len();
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

    /// Move to first row for a query.
    pub fn home(&mut self, _query: &str) {
        self.selected = 0;
    }

    /// Move to last row for a query.
    pub fn end(&mut self, query: &str) {
        let len = self.visible(query).len();
        self.selected = len.saturating_sub(1);
    }

    /// Start a draft for a new clip in the active group.
    pub fn begin_new(&mut self) {
        let group = self
            .group_names()
            .get(self.active_group)
            .cloned()
            .unwrap_or_default();
        self.draft = Some(PermanentDraft {
            id: None,
            group,
            name: String::new(),
            hotkey: String::new(),
            body: String::new(),
        });
    }

    /// Start a draft editing the clip with `id`, if loaded.
    pub fn begin_edit(&mut self, id: Uuid) {
        if self.body_omitted.contains(&id) {
            self.draft = None;
            return;
        }
        if let Some(clip) = self.permanents.iter().find(|c| c.id == id) {
            self.draft = Some(PermanentDraft {
                id: Some(id),
                group: clip.group.clone(),
                name: clip.name.clone(),
                hotkey: clip.hotkey.clone().unwrap_or_default(),
                body: clip.body.clone(),
            });
        }
    }

    /// Validate the draft into create params. Errors are string ids.
    ///
    /// # Errors
    ///
    /// Returns a `strings` id for empty name/group/body, a bad chord,
    /// or a hotkey already used by another permanent.
    pub fn validate_draft(&self) -> Result<PermanentCreateParams, &'static str> {
        let Some(draft) = &self.draft else {
            return Err("perm.invalid_name");
        };
        if draft.id.is_some_and(|id| self.body_omitted.contains(&id)) {
            return Err("perm.body_omitted");
        }
        if draft.name.trim().is_empty() {
            return Err("perm.invalid_name");
        }
        if draft.group.trim().is_empty() {
            return Err("perm.invalid_group");
        }
        if draft.body.is_empty() {
            return Err("perm.invalid_body");
        }
        let hotkey = if draft.hotkey.trim().is_empty() {
            None
        } else {
            let parsed =
                chord::parse_chord(draft.hotkey.trim()).map_err(|_| "config.invalid_chord")?;
            let normalised = chord::format_chord(&parsed);
            let conflict = self.permanents.iter().any(|clip| {
                if Some(clip.id) == draft.id {
                    return false;
                }
                clip.hotkey.as_deref().is_some_and(|other| {
                    chord::parse_chord(other).map_or_else(
                        |_| other == normalised,
                        |ev| chord::format_chord(&ev) == normalised,
                    )
                })
            });
            if conflict {
                return Err("perm.hotkey_conflict");
            }
            Some(normalised)
        };
        Ok(PermanentCreateParams {
            kind: None,
            run_in_shell: false,
            group: draft.group.trim().to_string(),
            name: draft.name.trim().to_string(),
            hotkey,
            body: draft.body.clone(),
        })
    }

    /// Drop one clip after the server confirms the delete.
    pub fn remove_confirmed(&mut self, id: Uuid) {
        self.permanents.retain(|clip| clip.id != id);
        self.clamp();
    }

    /// Clamp group and selection indices into range.
    fn clamp(&mut self) {
        let groups = self.visible_groups().len();
        if groups == 0 {
            self.active_group = 0;
        } else if self.active_group >= groups {
            self.active_group = groups - 1;
        }
        let visible = self.visible("").len();
        if visible == 0 {
            self.selected = 0;
        } else if self.selected >= visible {
            self.selected = visible - 1;
        }
    }
}
