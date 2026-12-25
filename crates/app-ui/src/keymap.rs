//! Popup key bindings with the documented v1 defaults.

use std::collections::HashMap;

/// Renderer-neutral key press handed to the keymap.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    /// Key name such as `"Enter"`, `"Escape"`, `"F5"`, `"ArrowUp"` or `"a"`.
    pub key: String,
    /// Control modifier held.
    pub ctrl: bool,
    /// Alt modifier held.
    pub alt: bool,
    /// Shift modifier held.
    pub shift: bool,
    /// Super (OS logo) modifier held.
    pub super_key: bool,
}

impl KeyEvent {
    /// Build an event; `super_key` starts cleared.
    #[must_use]
    pub fn new(key: String, ctrl: bool, alt: bool, shift: bool) -> Self {
        Self {
            key,
            ctrl,
            alt,
            shift,
            super_key: false,
        }
    }

    /// Canonical chord form used as the binding-table key.
    #[must_use]
    pub fn chord(&self) -> (String, bool, bool, bool, bool) {
        (
            self.key.to_lowercase(),
            self.ctrl,
            self.alt,
            self.shift,
            self.super_key,
        )
    }
}

/// Popup action resolved from a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Move selection up.
    NavigateUp,
    /// Move selection down.
    NavigateDown,
    /// Move selection one page up.
    PageUp,
    /// Move selection one page down.
    PageDown,
    /// Move selection to the first row.
    Home,
    /// Move selection to the last row.
    End,
    /// Paste the selected clip.
    Paste,
    /// Paste the selected history clip as plain text; a permanent or
    /// picture-only clip pastes as usual. Configured as `paste_into`.
    PasteInto,
    /// Close the popup without acting.
    Dismiss,
    /// Delete the selected clip.
    Remove,
    /// Edit the selected clip.
    Edit,
    /// Pin or unpin the selected clip.
    Pin,
    /// Re-fetch the list.
    Refresh,
    /// Switch to permanent group tab `1..=9`.
    GroupTab(u8),
    /// Paste the `1..=10`th clip line of the list.
    Row(u8),
    /// Mark or unmark the selected history clip, to paste or delete several.
    Select,
    /// Open the menu of the selected line.
    Menu,
    /// Search text typed by the user.
    TypeChar(char),
    /// No bound action.
    None,
}

/// Every action `popup.keys` can rebind, under its configuration name, in
/// the order a settings editor lists them.
pub const CONFIG_ACTIONS: &[(&str, Action)] = &[
    ("paste", Action::Paste),
    ("paste_into", Action::PasteInto),
    ("dismiss", Action::Dismiss),
    ("remove", Action::Remove),
    ("edit", Action::Edit),
    ("pin", Action::Pin),
    ("select", Action::Select),
    ("menu", Action::Menu),
    ("refresh", Action::Refresh),
    ("navigate_up", Action::NavigateUp),
    ("navigate_down", Action::NavigateDown),
    ("page_up", Action::PageUp),
    ("page_down", Action::PageDown),
    ("home", Action::Home),
    ("end", Action::End),
    ("row_1", Action::Row(1)),
    ("row_2", Action::Row(2)),
    ("row_3", Action::Row(3)),
    ("row_4", Action::Row(4)),
    ("row_5", Action::Row(5)),
    ("row_6", Action::Row(6)),
    ("row_7", Action::Row(7)),
    ("row_8", Action::Row(8)),
    ("row_9", Action::Row(9)),
    ("row_10", Action::Row(10)),
    ("group_1", Action::GroupTab(1)),
    ("group_2", Action::GroupTab(2)),
    ("group_3", Action::GroupTab(3)),
    ("group_4", Action::GroupTab(4)),
    ("group_5", Action::GroupTab(5)),
    ("group_6", Action::GroupTab(6)),
    ("group_7", Action::GroupTab(7)),
    ("group_8", Action::GroupTab(8)),
    ("group_9", Action::GroupTab(9)),
];

/// The default chord of row `n`: Ctrl+1 to Ctrl+9, then Ctrl+0.
fn row_chord(n: u8) -> (String, bool, bool, bool, bool) {
    ((n % 10).to_string(), true, false, false, false)
}

/// The default chord of [`Action::Select`]: Ctrl+Space.
fn select_chord() -> (String, bool, bool, bool, bool) {
    ("space".to_string(), true, false, false, false)
}

/// The default chords of [`Action::Menu`]: Shift+F10 and the menu key.
fn menu_chords() -> [(String, bool, bool, bool, bool); 2] {
    [
        ("f10".to_string(), false, false, true, false),
        ("menu".to_string(), false, false, false, false),
    ]
}

/// The default chords of an action added after keys became configurable: they
/// give way to a configuration that already uses them. The first is the one
/// Settings shows.
pub(crate) fn yielding_chords(action: Action) -> Vec<(String, bool, bool, bool, bool)> {
    match action {
        Action::Row(n) => vec![row_chord(n)],
        Action::Select => vec![select_chord()],
        Action::Menu => menu_chords().to_vec(),
        _ => Vec::new(),
    }
}

/// A `popup.keys` entry that was not applied, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedKey {
    /// The configured action name.
    pub action: String,
    /// What is wrong with the entry.
    pub reason: String,
}

impl SkippedKey {
    fn new(action: &str, reason: String) -> Self {
        Self {
            action: action.to_string(),
            reason,
        }
    }
}

/// Binding table from canonical chords to actions.
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    bindings: HashMap<(String, bool, bool, bool, bool), Action>,
}

impl Keymap {
    /// Binding table with the documented v1 defaults.
    #[must_use]
    pub fn defaults() -> Self {
        let mut map = Self::default();
        let plain = [
            ("ArrowUp", Action::NavigateUp),
            ("ArrowDown", Action::NavigateDown),
            ("PageUp", Action::PageUp),
            ("PageDown", Action::PageDown),
            ("Home", Action::Home),
            ("End", Action::End),
            ("Enter", Action::Paste),
            ("Escape", Action::Dismiss),
            ("Delete", Action::Remove),
            ("F5", Action::Refresh),
        ];
        for (key, action) in plain {
            map.bindings
                .insert((key.to_lowercase(), false, false, false, false), action);
        }
        map.bindings.insert(
            ("Enter".to_lowercase(), true, false, false, false),
            Action::PasteInto,
        );
        map.bindings.insert(
            ("e".to_lowercase(), true, false, false, false),
            Action::Edit,
        );
        map.bindings
            .insert(("p".to_lowercase(), true, false, false, false), Action::Pin);
        for n in 1_u8..=9 {
            map.bindings.insert(
                (n.to_string(), false, true, false, false),
                Action::GroupTab(n),
            );
        }
        for n in 1_u8..=10 {
            map.bindings.insert(row_chord(n), Action::Row(n));
        }
        map.bindings.insert(select_chord(), Action::Select);
        for chord in menu_chords() {
            map.bindings.insert(chord, Action::Menu);
        }
        map
    }

    /// Build defaults plus `popup.keys.*` overrides (action name to
    /// chord text), refusing the whole map for one bad entry.
    ///
    /// # Errors
    /// Returns a message for an unknown action, bad chord, or conflict.
    pub fn from_config_keys(
        keys: &std::collections::BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let (map, skipped) = Self::from_usable_keys(keys);
        match skipped.into_iter().next() {
            Some(bad) => Err(bad.reason),
            None => Ok(map),
        }
    }

    /// Build defaults plus every override that can be applied. An entry with
    /// an unknown action, a bad chord or a taken chord is left out, and its
    /// action keeps the default key. Never panics.
    #[must_use]
    pub fn from_usable_keys(
        keys: &std::collections::BTreeMap<String, String>,
    ) -> (Self, Vec<SkippedKey>) {
        let mut skipped = Vec::new();
        let mut overrides = Vec::with_capacity(keys.len());
        for (name, chord_text) in keys {
            let parsed = CONFIG_ACTIONS
                .iter()
                .find(|(known, _)| known == name)
                .ok_or_else(|| crate::strings::text("keys.unknown_action").replace("{name}", name))
                .and_then(|(_, action)| {
                    crate::chord::parse_popup_chord(chord_text)
                        .map(|event| (*action, event))
                        .map_err(|error| error.to_string())
                });
            match parsed {
                Ok((action, event)) => overrides.push((name, action, event)),
                Err(reason) => skipped.push(SkippedKey::new(name, reason)),
            }
        }
        // Leaving one out brings its default back, which an override accepted
        // before may have taken: start over until the rest fits.
        loop {
            match Self::with_overrides(&overrides) {
                Ok(map) => return (map, skipped),
                Err((index, reason)) => {
                    skipped.push(SkippedKey::new(overrides.remove(index).0, reason));
                }
            }
        }
    }

    /// The defaults with `overrides`, or the first one whose chord is taken.
    fn with_overrides(overrides: &[(&String, Action, KeyEvent)]) -> Result<Self, (usize, String)> {
        let mut map = Self::defaults();
        // Free every overridden action first, so that overrides may trade
        // chords in any order. Row keys and Select come last: they give way
        // to a configuration that already uses their chord.
        map.bindings.retain(|_, bound| {
            yielding_chords(*bound).is_empty()
                && overrides.iter().all(|(_, action, _)| action != bound)
        });
        for (index, (_, action, event)) in overrides.iter().enumerate() {
            map.bind(*action, event.clone())
                .map_err(|reason| (index, reason))?;
        }
        for (_, action) in CONFIG_ACTIONS {
            if overrides.iter().all(|(_, other, _)| other != action) {
                for chord in yielding_chords(*action) {
                    map.bindings.entry(chord).or_insert(*action);
                }
            }
        }
        Ok(map)
    }

    /// The chord bound to `action`, if any.
    #[must_use]
    pub fn chord_for(&self, action: Action) -> Option<KeyEvent> {
        self.bindings
            .iter()
            .filter(|(_, bound)| **bound == action)
            .map(|(chord, _)| chord)
            // An action bound twice reports the same chord every time: the
            // menu's is the one that every keyboard has.
            .min_by_key(|chord| (chord.0 == "menu", *chord))
            .map(|(key, ctrl, alt, shift, super_key)| KeyEvent {
                key: key.clone(),
                ctrl: *ctrl,
                alt: *alt,
                shift: *shift,
                super_key: *super_key,
            })
    }

    /// Whether this exact chord has a binding, without resolving its action.
    pub(crate) fn has_binding(&self, event: &KeyEvent) -> bool {
        self.bindings.contains_key(&event.chord())
    }

    /// Resolve an event to its action, falling back to typing.
    #[must_use]
    pub fn action_for(&self, event: &KeyEvent) -> Option<Action> {
        if let Some(action) = self.bindings.get(&event.chord()) {
            return Some(*action);
        }
        if !event.ctrl && !event.alt && !event.super_key && event.key.chars().count() == 1 {
            return event
                .key
                .chars()
                .next()
                .filter(|c| c.is_alphanumeric())
                .map(Action::TypeChar);
        }
        Option::None
    }

    /// Bind an action to a chord, refusing occupied chords.
    ///
    /// # Errors
    ///
    /// Returns a message naming the chord when it is already bound.
    #[allow(clippy::needless_pass_by_value)]
    pub fn bind(&mut self, action: Action, chord: KeyEvent) -> Result<(), String> {
        let key = chord.chord();
        if self.bindings.contains_key(&key) {
            return Err(crate::strings::text("keys.chord_bound")
                .replace("{key}", &format!("{:?}", chord.key)));
        }
        self.bindings.insert(key, action);
        Ok(())
    }
}
