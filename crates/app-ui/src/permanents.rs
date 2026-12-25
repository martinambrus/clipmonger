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
    /// Paste body or macro source.
    pub body: String,
    /// Paste or macro.
    pub kind: PermanentKind,
    /// A macro runs its programs through a shell.
    pub run_in_shell: bool,
    /// A macro's JavaScript; blank is none.
    pub js: String,
    /// Whether the script may run here.
    pub js_on: bool,
}

/// Whether the macro `clip` works on a clicked history clip.
/// `omitted_need_clip` answers for a body that was left out of the list.
#[must_use]
pub fn needs_clip<S: std::hash::BuildHasher>(
    clip: &PermanentClip,
    omitted_need_clip: &std::collections::HashSet<Uuid, S>,
) -> bool {
    clip.kind == PermanentKind::Macro
        && (omitted_need_clip.contains(&clip.id)
            || clipmonger_macrolib::parse(&clip.body).needs().clicked)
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
    /// Those of them that are macros working on a clicked clip.
    pub omitted_need_clip: std::collections::HashSet<Uuid>,
    // The start of each omitted body, to search by and for nothing else.
    omitted_search: std::collections::HashMap<Uuid, String>,
    groups: Vec<PermanentGroupInfo>,
    // The editor's own selection: the popup's must never reach a hidden group.
    editor_group: Option<String>,
    editor_clip: Option<Uuid>,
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

    /// The group open in the editor, hidden ones included; the first one the
    /// popup shows until another is chosen.
    #[must_use]
    pub fn editor_group(&self) -> Option<&PermanentGroupInfo> {
        self.groups
            .iter()
            .find(|g| Some(&g.name) == self.editor_group.as_ref())
            .or_else(|| self.groups.iter().find(|g| !g.system))
            .or_else(|| self.groups.first())
    }

    /// Open `name` in the editor.
    pub fn select_editor_group(&mut self, name: &str) {
        self.editor_group = Some(name.to_string());
        self.editor_clip = None;
    }

    /// The clips of the editor's group, in store order.
    #[must_use]
    pub fn editor_clips(&self) -> Vec<&PermanentClip> {
        let Some(group) = self.editor_group() else {
            return Vec::new();
        };
        self.permanents
            .iter()
            .filter(|clip| clip.group == group.name && clip.kind != PermanentKind::System)
            .collect()
    }

    /// Select a clip of the editor's group.
    pub fn select_editor_clip(&mut self, id: Uuid) {
        self.editor_clip = Some(id);
    }

    /// The editor's selected clip; the first one until another is chosen.
    #[must_use]
    pub fn editor_selected(&self) -> Option<Uuid> {
        let clips = self.editor_clips();
        clips
            .iter()
            .find(|clip| Some(clip.id) == self.editor_clip)
            .or_else(|| clips.first())
            .map(|clip| clip.id)
    }

    /// Ids of the macros, for their marker in the popup.
    #[must_use]
    pub fn macro_ids(&self) -> std::collections::HashSet<Uuid> {
        self.permanents
            .iter()
            .filter(|clip| clip.kind == PermanentKind::Macro)
            .map(|clip| clip.id)
            .collect()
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
        self.omitted_need_clip = list
            .iter()
            .zip(raw.as_array().into_iter().flatten())
            .filter(|(_, row)| row["needs_clip"] == true)
            .map(|(clip, _)| clip.id)
            .collect();
        self.omitted_search = list
            .iter()
            .zip(raw.as_array().into_iter().flatten())
            .filter_map(|(clip, row)| Some((clip.id, row["search_body"].as_str()?.to_string())))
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
                clip.name.to_lowercase().contains(&q)
                    || self.searchable(clip).to_lowercase().contains(&q)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// The body to search: the start of it where the list left it out.
    fn searchable<'a>(&'a self, clip: &'a PermanentClip) -> &'a str {
        self.omitted_search.get(&clip.id).unwrap_or(&clip.body)
    }

    /// Permanents of every user-visible group matching `query` over name and
    /// body (case-insensitive), in store order. System rows stay hidden.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&PermanentClip> {
        let q = query.to_lowercase();
        let shown = self.group_names();
        self.permanents
            .iter()
            .filter(|clip| {
                clip.kind != PermanentKind::System
                    && shown.contains(&clip.group)
                    && (clip.name.to_lowercase().contains(&q)
                        || self.searchable(clip).to_lowercase().contains(&q))
            })
            .collect()
    }

    /// Search user-visible permanent names and bodies with the history mode.
    #[must_use]
    pub fn search_pattern(
        &self,
        pattern: &clipmonger_core::search_matcher::SearchPattern,
    ) -> Vec<(&PermanentClip, u8)> {
        let shown = self.group_names();
        self.permanents
            .iter()
            .filter(|clip| clip.kind != PermanentKind::System && shown.contains(&clip.group))
            .filter_map(|clip| {
                pattern
                    .rank_parts(&[&clip.name, self.searchable(clip)])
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
            .editor_group()
            .map(|group| group.name.clone())
            .unwrap_or_default();
        self.draft = Some(PermanentDraft {
            id: None,
            group,
            name: String::new(),
            hotkey: String::new(),
            body: String::new(),
            kind: PermanentKind::Paste,
            run_in_shell: false,
            js: String::new(),
            js_on: true,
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
                kind: clip.kind,
                run_in_shell: clip.run_in_shell,
                js: clip.js.clone().unwrap_or_default(),
                // A script written from here on is the user's own.
                js_on: clip.script().is_none() || clip.js_on,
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
        let is_macro = draft.kind == PermanentKind::Macro;
        let scripted = !draft.js.trim().is_empty();
        if draft.body.is_empty() && !(is_macro && scripted) {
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
            kind: is_macro.then_some(PermanentKind::Macro),
            run_in_shell: is_macro && draft.run_in_shell,
            // Kept by a clip turned into plain text, which never runs it.
            js: scripted.then(|| draft.js.clone()),
            js_on: is_macro && scripted && draft.js_on,
            group: draft.group.trim().to_string(),
            name: draft.name.trim().to_string(),
            hotkey,
            body: draft.body.clone(),
        })
    }

    /// The stored clip `id` with the validated draft's values.
    #[must_use]
    pub fn updated_clip(&self, id: Uuid, params: PermanentCreateParams) -> Option<PermanentClip> {
        let mut clip = self.permanents.iter().find(|c| c.id == id)?.clone();
        clip.group = params.group;
        clip.name = params.name;
        clip.hotkey = params.hotkey;
        clip.body = params.body;
        clip.kind = params.kind.unwrap_or(PermanentKind::Paste);
        clip.run_in_shell = params.run_in_shell;
        clip.js = params.js;
        clip.js_on = params.js_on;
        Some(clip)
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

#[cfg(test)]
mod omitted_body_tests {
    use super::PermanentsVm;
    use clipmonger_core::search_matcher::{SearchMode, SearchPattern};
    use serde_json::json;

    #[test]
    fn a_clip_listed_without_its_body_is_found_by_the_start_of_it() {
        let mut vm = PermanentsVm::new();
        assert!(
            vm.apply_groups(&json!({"groups": [{"name": "Work", "system": false, "count": 1}]}))
        );
        assert!(vm.apply_list(&json!({"permanents": [{
            "id": "00000000-0000-0000-0000-000000000001",
            "group": "Work",
            "name": "Big",
            "kind": "Paste",
            "body": "",
            "body_omitted": true,
            "search_body": "Needle and hay",
            "rev": {"wall_ms": 1, "dev": "test"},
        }]})));
        assert_eq!(vm.visible("needle"), [0]);
        assert_eq!(vm.search("needle").len(), 1);
        let pattern = SearchPattern::new("needle", SearchMode::Words).expect("pattern");
        assert_eq!(vm.search_pattern(&pattern).len(), 1);
        // It is for search only: the body is not there to paste or save.
        assert_eq!(vm.permanents[0].body, "");
        assert!(vm.apply_list(&json!({"permanents": []})));
        assert_eq!(vm.visible("needle"), [] as [usize; 0]);
    }
}
