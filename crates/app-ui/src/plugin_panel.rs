//! The "Plugins" tab of Settings without the drawing: what the service lists,
//! what each choice sends and what a reply changes. The list kept here is also
//! what the menus read.

use std::collections::HashMap;

use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{macro_text, strings};

/// Longest shown name of a plugin, in characters.
pub const NAME_CHARS: usize = 64;
/// Longest shown label of a menu item.
pub const LABEL_CHARS: usize = 48;
const VERSION_CHARS: usize = 32;
const MESSAGE_CHARS: usize = 200;

/// Text from outside as one bounded line: at most `max` characters and a mark
/// that there was more.
#[must_use]
pub fn line(text: &str, max: usize) -> String {
    let cut: String = text.chars().take(max).collect();
    let shown = macro_text::visible(&cut);
    let mut out: String = shown.chars().take(max).collect();
    if cut.len() < text.len() || out.len() < shown.len() {
        out.push('…');
    }
    out
}

/// One `plugin.*` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    List {
        locale: Option<String>,
    },
    Permissions {
        id: String,
        locale: Option<String>,
    },
    /// With `question` the user's yes; without, a restart.
    Enable {
        id: String,
        question: Option<String>,
    },
    Disable {
        id: String,
    },
    Remove {
        id: String,
    },
    Install {
        path: String,
        replace: bool,
    },
    /// A chosen menu entry. Only one of the clip menu names a clip and the
    /// window it was chosen for.
    Invoke {
        plugin: String,
        item: String,
        clip: Option<Uuid>,
        target: Option<u64>,
    },
}

impl Request {
    #[must_use]
    pub fn method(&self) -> &'static str {
        match self {
            Self::List { .. } => "plugin.list",
            Self::Permissions { .. } => "plugin.permissions",
            Self::Enable { .. } => "plugin.enable",
            Self::Disable { .. } => "plugin.disable",
            Self::Remove { .. } => "plugin.remove",
            Self::Install { .. } => "plugin.install",
            Self::Invoke { .. } => "plugin.invoke",
        }
    }

    #[must_use]
    pub fn params(&self) -> Value {
        let localised = |mut params: Value, locale: &Option<String>| {
            if let Some(locale) = locale {
                params["locale"] = json!(locale);
            }
            params
        };
        match self {
            Self::List { locale } => localised(json!({}), locale),
            Self::Permissions { id, locale } => localised(json!({"id": id}), locale),
            Self::Enable {
                id,
                question: Some(question),
            } => json!({"id": id, "question": question}),
            Self::Enable { id, question: None } | Self::Disable { id } | Self::Remove { id } => {
                json!({"id": id})
            }
            Self::Install { path, replace } => json!({"path": path, "replace": replace}),
            Self::Invoke {
                plugin,
                item,
                clip,
                target,
            } => {
                let mut params = json!({"plugin": plugin, "item": item});
                if let Some(clip) = clip {
                    params["clip"] = json!(clip);
                }
                if let Some(target) = target {
                    params["target_hwnd"] = json!(target);
                }
                params
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Invalid,
    NotEnabled,
    Changed,
    Off,
    Starting,
    Running,
    Restarting,
    Stopped,
}

/// What can be done with a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Enable,
    Start,
    Disable,
    Remove,
}

impl State {
    fn from_wire(state: &str) -> Self {
        match state {
            "not_enabled" => Self::NotEnabled,
            "changed" => Self::Changed,
            "off" => Self::Off,
            "starting" => Self::Starting,
            "running" => Self::Running,
            "restarting" => Self::Restarting,
            "stopped" => Self::Stopped,
            _ => Self::Invalid,
        }
    }

    #[must_use]
    pub fn text_id(self) -> &'static str {
        match self {
            Self::Invalid => "plugin.state_invalid",
            Self::NotEnabled => "plugin.state_not_enabled",
            Self::Changed => "plugin.state_changed",
            Self::Off => "plugin.state_off",
            Self::Starting => "plugin.state_starting",
            Self::Running => "plugin.state_running",
            Self::Restarting => "plugin.state_restarting",
            Self::Stopped => "plugin.state_stopped",
        }
    }

    #[must_use]
    pub fn actions(self) -> &'static [Action] {
        match self {
            Self::Invalid => &[Action::Remove],
            Self::NotEnabled | Self::Changed => &[Action::Enable, Action::Remove],
            Self::Stopped => &[Action::Start, Action::Disable, Action::Remove],
            Self::Off | Self::Starting | Self::Running | Self::Restarting => {
                &[Action::Disable, Action::Remove]
            }
        }
    }
}

/// Every code of a problem, or of why a folder is not usable.
pub const CODES: &[(&str, &str)] = &[
    ("crashed", "plugin.code_crashed"),
    ("no_answer", "plugin.code_no_answer"),
    ("bad_message", "plugin.code_bad_message"),
    ("too_much", "plugin.code_too_much"),
    ("denied_often", "plugin.code_denied_often"),
    ("stopped_reading", "plugin.code_stopped_reading"),
    ("start_failed", "plugin.code_start_failed"),
    ("version", "plugin.code_version"),
    ("bad_manifest", "plugin.code_bad_manifest"),
    ("unknown_capability", "plugin.code_unknown_capability"),
    ("bad_id", "plugin.code_bad_id"),
    ("id_mismatch", "plugin.code_id_mismatch"),
    ("entrypoint", "plugin.code_entrypoint"),
    ("link", "plugin.code_link"),
    ("too_large", "plugin.code_too_large"),
    ("too_many_files", "plugin.code_too_many_files"),
    ("bad_locale", "plugin.code_bad_locale"),
    ("unreadable", "plugin.code_unreadable"),
];

fn code_text(code: &str) -> Option<&'static str> {
    let (_, id) = CODES.iter().find(|(known, _)| *known == code)?;
    Some(strings::text(id))
}

/// The sentence for a permission; a permission this version lacks by name.
#[must_use]
pub fn permission_text(name: &str) -> String {
    let id = match name {
        "clips.read" => "plugin.cap_clips_read",
        "clips.write" => "plugin.cap_clips_write",
        "paste.execute" => "plugin.cap_paste_execute",
        "events.capture" => "plugin.cap_events_capture",
        "ui.contribute" => "plugin.cap_ui_contribute",
        "config.read" => "plugin.cap_config_read",
        _ => return line(name, NAME_CHARS),
    };
    strings::text(id).to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    /// `clip` or `tray`.
    pub place: String,
    /// As the service sent it: show it through [`line`].
    pub label: String,
}

/// A listed plugin. `name` and `version` are shown through [`line`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub state: State,
    pub problem: Option<String>,
    pub permissions: Vec<String>,
    pub items: Vec<Item>,
}

impl Plugin {
    #[must_use]
    pub fn shown_name(&self) -> String {
        line(&self.name, NAME_CHARS)
    }

    #[must_use]
    pub fn shown_version(&self) -> String {
        line(&self.version, VERSION_CHARS)
    }

    #[must_use]
    pub fn problem_text(&self) -> Option<&'static str> {
        self.problem.as_deref().and_then(code_text)
    }
}

/// What the user is asked before a plugin is enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub question: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub permissions: Vec<String>,
}

impl Question {
    #[must_use]
    pub fn title(&self) -> String {
        strings::text("plugin.prompt_title").replace("{name}", &line(&self.name, NAME_CHARS))
    }

    #[must_use]
    pub fn shown_version(&self) -> String {
        line(&self.version, VERSION_CHARS)
    }
}

fn string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn names(value: &Value) -> Vec<String> {
    array(value, "permissions")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn plugin(value: &Value) -> Plugin {
    Plugin {
        id: string(value, "id"),
        name: string(value, "name"),
        version: string(value, "version"),
        state: State::from_wire(&string(value, "state")),
        problem: value
            .get("problem")
            .and_then(Value::as_str)
            .map(str::to_string),
        permissions: names(value),
        items: array(value, "items")
            .iter()
            .map(|item| Item {
                id: string(item, "id"),
                place: string(item, "place"),
                label: string(item, "label"),
            })
            .collect(),
    }
}

/// Whether a list is on its way, and whether one more is to follow it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Listing {
    #[default]
    Idle,
    Out,
    OutAndStale,
}

/// The plugins as last listed, and what the tab is in the middle of.
#[derive(Debug, Clone, Default)]
pub struct Panel {
    /// `plugins.enabled`; `None` until listed, and with a service that has no
    /// plugins.
    pub enabled: Option<bool>,
    pub plugins: Vec<Plugin>,
    /// The language of the last list asked for.
    pub locale: Option<String>,
    listing: Listing,
    /// The folder typed for an install.
    pub path: String,
    pub installing: bool,
    /// The folder whose plugin is installed already, while the user decides.
    pub replacing: Option<String>,
    pub install_error: Option<String>,
    /// The plugin whose question the user asked for and has not got.
    pub asked: Option<String>,
    pub question: Option<Question>,
    /// The plugin whose removal waits for a yes.
    pub removing: Option<String>,
    /// Why the last action on a plugin failed, by id.
    pub errors: HashMap<String, String>,
    /// Scroll the prompt into view at the next frame.
    pub reveal: bool,
}

impl Panel {
    /// Ask for the list. While one call is out, only one more is remembered.
    pub fn refresh(&mut self, locale: Option<String>) -> Option<Request> {
        self.locale = locale;
        if self.listing != Listing::Idle {
            self.listing = Listing::OutAndStale;
            return None;
        }
        self.listing = Listing::Out;
        Some(Request::List {
            locale: self.locale.clone(),
        })
    }

    /// The tab is opened: a question that was never answered can be asked
    /// again.
    pub fn opened(&mut self) {
        self.asked = None;
        self.replacing = None;
        self.removing = None;
    }

    /// "Enable…": have the service put its question.
    pub fn ask(&mut self, id: &str) -> Request {
        self.errors.remove(id);
        self.removing = None;
        self.question = None;
        self.asked = Some(id.to_string());
        Request::Permissions {
            id: id.to_string(),
            locale: self.locale.clone(),
        }
    }

    /// A `plugin.confirm` push. Only the one asked for is shown.
    pub fn pushed(&mut self, params: &Value) {
        let id = string(params, "id");
        if self.asked.as_deref() != Some(id.as_str()) {
            return;
        }
        self.asked = None;
        self.reveal = true;
        self.question = Some(Question {
            question: string(params, "question"),
            id,
            name: string(params, "name"),
            version: string(params, "version"),
            permissions: names(params),
        });
    }

    /// The yes to the question on screen.
    pub fn yes(&mut self) -> Option<Request> {
        let question = self.question.take()?;
        Some(Request::Enable {
            id: question.id,
            question: Some(question.question),
        })
    }

    pub fn start(&mut self, id: &str) -> Request {
        self.errors.remove(id);
        Request::Enable {
            id: id.to_string(),
            question: None,
        }
    }

    pub fn disable(&mut self, id: &str) -> Request {
        self.errors.remove(id);
        Request::Disable { id: id.to_string() }
    }

    /// "Remove…": nothing is sent before the yes.
    pub fn ask_remove(&mut self, id: &str) {
        self.errors.remove(id);
        self.question = None;
        self.asked = None;
        self.removing = Some(id.to_string());
        self.reveal = true;
    }

    pub fn remove_yes(&mut self) -> Option<Request> {
        self.removing.take().map(|id| Request::Remove { id })
    }

    pub fn install(&mut self) -> Option<Request> {
        let path = self.path.trim().to_string();
        if path.is_empty() || self.installing {
            return None;
        }
        self.install_error = None;
        self.replacing = None;
        self.installing = true;
        Some(Request::Install {
            path,
            replace: false,
        })
    }

    pub fn replace_yes(&mut self) -> Option<Request> {
        let path = self.replacing.take()?;
        self.installing = true;
        Some(Request::Install {
            path,
            replace: true,
        })
    }

    /// Take the answer to `request`. Returns what is to be asked next.
    pub fn reply(
        &mut self,
        request: &Request,
        outcome: Result<Value, IpcError>,
    ) -> Option<Request> {
        match request {
            Request::List { .. } => {
                let stale = std::mem::take(&mut self.listing) == Listing::OutAndStale;
                match outcome {
                    Ok(reply) => self.listed(&reply),
                    Err(error) if error.code == "unknown_method" => {
                        self.enabled = None;
                        self.plugins.clear();
                    }
                    // Kept as it was: the next change or reconnect asks again.
                    Err(_) => {}
                }
                if stale {
                    return self.refresh(self.locale.clone());
                }
            }
            Request::Permissions { id, .. } => {
                if let Err(error) = outcome {
                    if self.asked.as_ref() == Some(id) {
                        self.asked = None;
                    }
                    self.failed(id, &error);
                }
            }
            Request::Enable { id, question } => {
                if let Err(error) = outcome {
                    if question.is_none() && error.code == "confirm_required" {
                        return Some(self.ask(id));
                    }
                    self.failed(id, &error);
                }
            }
            Request::Disable { id } | Request::Remove { id } => {
                if let Err(error) = outcome {
                    self.failed(id, &error);
                }
            }
            Request::Install { path, replace } => {
                self.installing = false;
                match outcome {
                    Ok(_) => self.path.clear(),
                    Err(error) if error.code == "exists" && !replace => {
                        self.replacing = Some(path.clone());
                        self.reveal = true;
                    }
                    Err(error) => self.install_error = Some(install_failure(&error)),
                }
            }
            // The popup is gone by now: the app shows a refusal.
            Request::Invoke { .. } => {}
        }
        None
    }

    fn failed(&mut self, id: &str, error: &IpcError) {
        let message = match error.code.as_str() {
            "changed" | "unknown_confirm" => strings::text("plugin.changed").to_string(),
            "invalid" => code_text(&error.message)
                .map_or_else(|| line(&error.message, MESSAGE_CHARS), str::to_string),
            _ => line(&error.message, MESSAGE_CHARS),
        };
        self.errors.insert(id.to_string(), message);
    }

    fn listed(&mut self, reply: &Value) {
        self.enabled = reply.get("enabled").and_then(Value::as_bool);
        self.plugins = array(reply, "plugins").iter().map(plugin).collect();
        let plugins = &self.plugins;
        let found = |id: &str| plugins.iter().find(|plugin| plugin.id == id);
        self.errors.retain(|id, _| found(id).is_some());
        if self
            .removing
            .as_deref()
            .is_some_and(|id| found(id).is_none())
        {
            self.removing = None;
        }
        // A question about a plugin that is gone, or already allowed, is
        // over. "Start" asks while the list still says `stopped`.
        let open = |id: &str| {
            found(id).is_some_and(|plugin| {
                matches!(
                    plugin.state,
                    State::NotEnabled | State::Changed | State::Stopped
                )
            })
        };
        if self.question.as_ref().is_some_and(|asked| !open(&asked.id)) {
            self.question = None;
        }
    }
}

fn install_failure(error: &IpcError) -> String {
    let inside = error.message == "inside_plugins";
    match error.code.as_str() {
        "invalid" if inside => strings::text("plugin.inside").to_string(),
        "invalid" => code_text(&error.message)
            .unwrap_or_else(|| strings::text("plugin.install_failed"))
            .to_string(),
        // The only thing the service can refuse in the request itself.
        "invalid_params" => strings::text("plugin.path_relative").to_string(),
        _ => strings::text("plugin.install_failed").to_string(),
    }
}
