//! Export and import in Settings, without the drawing: what each choice sends,
//! what a reply changes, and when the service is asked how far a job is.
//!
//! The bridge runs one call at a time, so a long export or import is a job on
//! the service that is started and then asked about on a timer.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

/// How long between two questions about a running job.
pub const POLL_EVERY: Duration = Duration::from_millis(200);

/// Longest group name part of a proposed file name, in bytes.
const FILE_STEM_MAX: usize = 100;

/// Which permanent clips an export holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permanents {
    None,
    All,
    Groups(Vec<String>),
}

/// One call about an export or import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Export {
        path: String,
        history: bool,
        permanents: Permanents,
        settings: bool,
        sources: bool,
        overwrite: bool,
    },
    ExportSettings {
        path: String,
        overwrite: bool,
    },
    /// Check what importing `path` would do.
    Plan {
        path: String,
        settings: bool,
    },
    Apply {
        path: String,
        digest: String,
        settings: bool,
        /// What the check listed about the settings.
        settings_digest: Option<String>,
    },
    /// Check what a settings file would change.
    CheckSettings {
        path: String,
    },
    ApplySettings {
        path: String,
        digest: String,
    },
    Status(u64),
    Cancel(u64),
}

impl Request {
    #[must_use]
    pub fn method(&self) -> &'static str {
        match self {
            Self::Export { .. } => "transfer.export",
            Self::ExportSettings { .. } => "config.export",
            Self::Plan { .. } => "transfer.plan",
            Self::Apply { .. } => "transfer.apply",
            Self::CheckSettings { .. } | Self::ApplySettings { .. } => "config.import",
            Self::Status(_) => "transfer.status",
            Self::Cancel(_) => "transfer.cancel",
        }
    }

    #[must_use]
    pub fn params(&self) -> Value {
        match self {
            Self::Export {
                path,
                history,
                permanents,
                settings,
                sources,
                overwrite,
            } => {
                let permanents = match permanents {
                    Permanents::None => Value::Bool(false),
                    Permanents::All => Value::Bool(true),
                    Permanents::Groups(names) => json!(names),
                };
                json!({
                    "path": path,
                    "history": history,
                    "permanents": permanents,
                    "settings": settings,
                    "sources": sources,
                    "overwrite": overwrite,
                })
            }
            Self::ExportSettings { path, overwrite } => {
                json!({"path": path, "overwrite": overwrite})
            }
            Self::Plan { path, settings } => json!({"path": path, "settings": settings}),
            Self::Apply {
                path,
                digest,
                settings,
                settings_digest,
            } => json!({
                "path": path,
                "digest": digest,
                "settings": settings,
                "settings_digest": settings_digest,
            }),
            Self::CheckSettings { path } => json!({"path": path, "dry_run": true}),
            Self::ApplySettings { path, digest } => {
                json!({"path": path, "digest": digest, "dry_run": false})
            }
            Self::Status(job) | Self::Cancel(job) => json!({"job": job}),
        }
    }

    /// Whether the call belongs to the Export part of the panel.
    #[must_use]
    pub fn is_export(&self) -> bool {
        matches!(self, Self::Export { .. } | Self::ExportSettings { .. })
    }

    /// The same export, replacing a file that exists.
    fn replacing(&self) -> Option<Self> {
        let mut again = self.clone();
        match &mut again {
            Self::Export { overwrite, .. } | Self::ExportSettings { overwrite, .. } => {
                *overwrite = true;
            }
            _ => return None,
        }
        Some(again)
    }
}

/// How the last export or import ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done(Request, Value),
    /// The service's words, which may say that settings were applied.
    Failed(String),
    Cancelled(String),
}

/// The export or import under way.
#[derive(Debug, Clone)]
pub struct Busy {
    pub request: Request,
    /// The job on the service, once it is started.
    pub job: Option<u64>,
    pub done: u64,
    pub total: u64,
    pub cancelling: bool,
    /// A status question is on its way.
    asking: bool,
    due: Instant,
}

/// A checked import: what was asked and what the service answered.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub request: Request,
    pub reply: Value,
}

impl Checked {
    /// The settings changes the file asks for.
    #[must_use]
    pub fn settings(&self) -> Option<&Value> {
        match self.request {
            Request::CheckSettings { .. } => Some(&self.reply),
            _ => self.reply.get("settings"),
        }
    }

    fn changed_keys(&self) -> Vec<String> {
        changed_keys(self.settings())
    }

    /// Whether importing would change anything.
    #[must_use]
    pub fn has_work(&self) -> bool {
        match &self.request {
            Request::CheckSettings { .. } => !self.changed_keys().is_empty(),
            Request::Plan { settings, .. } => {
                let count = |pointer: &str| {
                    self.reply
                        .pointer(pointer)
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                };
                count("/history/new") + count("/permanents/new") + count("/new_groups/count") > 0
                    || (*settings && !self.changed_keys().is_empty())
            }
            _ => false,
        }
    }
}

/// The keys of a reply's `changes`.
#[must_use]
pub fn changed_keys(settings: Option<&Value>) -> Vec<String> {
    settings
        .and_then(|reply| reply.get("changes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|change| change.get("key").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// The keys of the settings whose change the reply does not show in full:
/// what cannot be read cannot be agreed to.
#[must_use]
pub fn unshown_keys(settings: Option<&Value>) -> Vec<&str> {
    settings
        .and_then(|reply| reply.get("unshown"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// What a reply asks the app to do next.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Followup {
    pub send: Option<Request>,
    /// Settings may have changed: these keys, to be read again.
    pub refresh: Option<Vec<String>>,
}

/// The Export and Import parts of the Databases tab.
#[allow(clippy::struct_excessive_bools)] // One flag per checkbox.
#[derive(Debug, Clone)]
pub struct Panel {
    pub history: bool,
    pub permanents: bool,
    /// Every group, else the ones in `groups`.
    pub all_groups: bool,
    pub groups: BTreeSet<String>,
    pub settings: bool,
    pub sources: bool,
    pub path: String,
    pub settings_path: String,
    pub import_path: String,
    /// "Also import the settings".
    pub apply_settings: bool,
    pub busy: Option<Busy>,
    /// The export that found its file there, waiting for a yes.
    pub overwrite: Option<Request>,
    pub checked: Option<Checked>,
    /// With `true` for the export of settings alone.
    pub export_outcome: Option<(bool, Outcome)>,
    pub import_outcome: Option<Outcome>,
    /// Scroll the export part into view at the next frame.
    pub reveal: bool,
    /// Scroll to a new import summary or result at the next frame.
    pub reveal_import: bool,
    home: PathBuf,
}

/// The user's home folder.
fn home_dir() -> PathBuf {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name).map_or_else(PathBuf::new, PathBuf::from)
}

/// A group name as part of a file name on every system.
#[must_use]
pub fn file_stem(group: &str) -> String {
    let mut stem = String::new();
    for c in group.chars() {
        let c = if c.is_alphanumeric() || " -_.".contains(c) {
            c
        } else {
            '_'
        };
        if stem.len() + c.len_utf8() > FILE_STEM_MAX {
            break;
        }
        stem.push(c);
    }
    let stem = stem.trim_matches([' ', '.']);
    if stem.is_empty() {
        "group".to_string()
    } else {
        stem.to_string()
    }
}

/// Whether the path names a settings file rather than clips.
fn is_settings_file(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
}

impl Default for Panel {
    fn default() -> Self {
        Self::new(home_dir())
    }
}

impl Panel {
    #[must_use]
    pub fn new(home: PathBuf) -> Self {
        let file = |name: &str| home.join(name).display().to_string();
        Self {
            history: true,
            permanents: true,
            all_groups: true,
            groups: BTreeSet::new(),
            settings: true,
            sources: false,
            path: file("clipmonger-export.zip"),
            settings_path: file("clipmonger-settings.toml"),
            import_path: String::new(),
            apply_settings: false,
            busy: None,
            overwrite: None,
            checked: None,
            export_outcome: None,
            import_outcome: None,
            reveal: false,
            reveal_import: false,
            home,
        }
    }

    /// Set the export up to share one group and nothing else.
    pub fn export_group(&mut self, name: &str) {
        self.history = false;
        self.permanents = true;
        self.all_groups = false;
        self.groups = BTreeSet::from([name.to_string()]);
        self.settings = false;
        self.sources = false;
        let file = format!("clipmonger-{}.zip", file_stem(name));
        self.path = self.home.join(file).display().to_string();
        self.overwrite = None;
        self.export_outcome = None;
        self.reveal = true;
    }

    fn chosen(&self, available: &[String]) -> Permanents {
        if !self.permanents {
            Permanents::None
        } else if self.all_groups {
            Permanents::All
        } else {
            // A group deleted since it was ticked has no box to untick. No
            // groups listed means they have not arrived yet.
            let names: Vec<String> = self
                .groups
                .iter()
                .filter(|name| available.is_empty() || available.contains(name))
                .cloned()
                .collect();
            if names.is_empty() {
                Permanents::None
            } else {
                Permanents::Groups(names)
            }
        }
    }

    /// The export the choices ask for; `None` while nothing is chosen.
    #[must_use]
    pub fn export_request(&self, available: &[String]) -> Option<Request> {
        let path = self.path.trim();
        let permanents = self.chosen(available);
        let nothing = !self.history && !self.settings && permanents == Permanents::None;
        (!path.is_empty() && !nothing).then(|| Request::Export {
            path: path.to_string(),
            history: self.history,
            permanents,
            settings: self.settings,
            sources: self.sources && self.history,
            overwrite: false,
        })
    }

    #[must_use]
    pub fn export_settings_request(&self) -> Option<Request> {
        let path = self.settings_path.trim();
        (!path.is_empty()).then(|| Request::ExportSettings {
            path: path.to_string(),
            overwrite: false,
        })
    }

    #[must_use]
    pub fn check_request(&self) -> Option<Request> {
        let path = self.import_path.trim();
        if path.is_empty() {
            return None;
        }
        let path = path.to_string();
        Some(if is_settings_file(&path) {
            Request::CheckSettings { path }
        } else {
            Request::Plan {
                path,
                settings: false,
            }
        })
    }

    /// Check again with the settings box as it now is.
    #[must_use]
    pub fn recheck_request(&self) -> Option<Request> {
        match &self.checked.as_ref()?.request {
            Request::Plan { path, .. } => Some(Request::Plan {
                path: path.clone(),
                settings: self.apply_settings,
            }),
            _ => None,
        }
    }

    /// The import of the summary on screen; `None` unless that summary is of
    /// the path and settings box as they are and has something to add.
    #[must_use]
    pub fn import_request(&self) -> Option<Request> {
        let checked = self.checked.as_ref().filter(|checked| checked.has_work())?;
        let digest = checked.reply.get("digest")?.as_str()?.to_string();
        match &checked.request {
            Request::Plan { path, settings }
                if path == self.import_path.trim()
                    && *settings == self.apply_settings
                    && (!*settings || unshown_keys(checked.settings()).is_empty()) =>
            {
                Some(Request::Apply {
                    path: path.clone(),
                    digest,
                    settings: *settings,
                    settings_digest: checked
                        .settings()
                        .and_then(|reply| reply.get("digest"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            }
            Request::CheckSettings { path }
                if path == self.import_path.trim()
                    && unshown_keys(checked.settings()).is_empty() =>
            {
                Some(Request::ApplySettings {
                    path: path.clone(),
                    digest,
                })
            }
            _ => None,
        }
    }

    /// Start `request` and return it to be sent; `None` while another runs.
    pub fn start(&mut self, request: Request, now: Instant) -> Option<Request> {
        if self.busy.is_some() {
            return None;
        }
        self.overwrite = None;
        if request.is_export() {
            self.export_outcome = None;
        } else {
            self.import_outcome = None;
            match &request {
                Request::CheckSettings { .. } => self.forget_check(),
                Request::Plan { path, .. } => {
                    let same = self.checked.as_ref().is_some_and(|checked| {
                        matches!(&checked.request, Request::Plan { path: old, .. } if old == path)
                    });
                    if !same {
                        self.forget_check();
                    }
                }
                _ => {}
            }
        }
        self.busy = Some(Busy {
            request: request.clone(),
            job: None,
            done: 0,
            total: 0,
            cancelling: false,
            asking: false,
            due: now,
        });
        Some(request)
    }

    /// Drop the summary without importing.
    pub fn forget_check(&mut self) {
        self.checked = None;
        self.apply_settings = false;
    }

    /// Stop the job under way; a job not yet started is stopped when it is.
    pub fn cancel(&mut self) -> Option<Request> {
        let busy = self.busy.as_mut()?;
        if busy.cancelling {
            return None;
        }
        busy.cancelling = true;
        busy.job.map(Request::Cancel)
    }

    /// The status question to send now, if one is due.
    pub fn poll(&mut self, now: Instant) -> Option<Request> {
        let busy = self.busy.as_mut()?;
        let job = busy.job?;
        if busy.asking || now < busy.due {
            return None;
        }
        busy.asking = true;
        Some(Request::Status(job))
    }

    /// Take the service's answer to `request`.
    pub fn reply(
        &mut self,
        request: &Request,
        outcome: Result<Value, IpcError>,
        now: Instant,
    ) -> Followup {
        let mut followup = Followup::default();
        let Some(busy) = self.busy.as_mut() else {
            return followup;
        };
        match request {
            // The job answers through its status.
            Request::Cancel(_) => {}
            Request::Status(job) => {
                if busy.job != Some(*job) {
                    return followup;
                }
                busy.asking = false;
                match outcome {
                    Err(error) => followup.refresh = self.finish(Err(error)),
                    Ok(status) => {
                        let number = |key: &str| status.get(key).and_then(Value::as_u64);
                        busy.done = number("done").unwrap_or(busy.done);
                        busy.total = number("total").unwrap_or(busy.total);
                        match status.get("state").and_then(Value::as_str) {
                            Some("running") => busy.due = now + POLL_EVERY,
                            Some("done") => {
                                let result = status.get("result").cloned().unwrap_or(Value::Null);
                                followup.refresh = self.finish(Ok(result));
                            }
                            _ => {
                                let text = |pointer: &str| {
                                    status
                                        .pointer(pointer)
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string()
                                };
                                let error =
                                    IpcError::new(&text("/error/code"), text("/error/message"));
                                followup.refresh = self.finish(Err(error));
                            }
                        }
                    }
                }
            }
            _ => {
                if busy.request != *request {
                    return followup;
                }
                match outcome {
                    Ok(body) => match body.get("job").and_then(Value::as_u64) {
                        Some(job) => {
                            busy.job = Some(job);
                            busy.due = now;
                            if busy.cancelling {
                                followup.send = Some(Request::Cancel(job));
                            }
                        }
                        None => followup.refresh = self.finish(Ok(body)),
                    },
                    Err(error) => followup.refresh = self.finish(Err(error)),
                }
            }
        }
        followup
    }

    /// End the request under way. Returns the settings keys to read again.
    fn finish(&mut self, end: Result<Value, IpcError>) -> Option<Vec<String>> {
        let request = self.busy.take()?.request;
        let refresh = match &request {
            // A failed import may still have applied the settings.
            Request::Apply { settings: true, .. } => Some(
                self.checked
                    .as_ref()
                    .map(Checked::changed_keys)
                    .unwrap_or_default(),
            ),
            Request::ApplySettings { .. } => end.is_ok().then(|| changed_keys(end.as_ref().ok())),
            _ => None,
        };
        if let Err(error) = &end {
            if error.code == "target_exists" {
                if let Some(again) = request.replacing() {
                    self.overwrite = Some(again);
                    return None;
                }
            }
        }
        let export = request.is_export();
        let settings_only = matches!(request, Request::ExportSettings { .. });
        // A check asked for by ticking the settings box leaves the reader
        // where the box is.
        let ticked = matches!(
            (&request, self.checked.as_ref().map(|checked| &checked.request)),
            (
                Request::Plan { path, settings },
                Some(Request::Plan { path: old, settings: before }),
            ) if path == old && settings != before && *settings == self.apply_settings
        );
        self.reveal_import |= !export && (!ticked || end.is_err());
        match (&request, end) {
            (Request::Plan { settings, .. }, Ok(reply)) => {
                self.apply_settings = *settings;
                self.checked = Some(Checked { request, reply });
            }
            (Request::CheckSettings { .. }, Ok(reply)) => {
                self.checked = Some(Checked { request, reply });
            }
            (_, end) => {
                let outcome = match end {
                    Ok(result) => Outcome::Done(request, result),
                    Err(error) if error.code == "cancelled" => Outcome::Cancelled(error.message),
                    Err(error) => Outcome::Failed(error.message),
                };
                if export {
                    self.export_outcome = Some((settings_only, outcome));
                } else {
                    self.forget_check();
                    self.import_outcome = Some(outcome);
                }
            }
        }
        refresh
    }
}

#[cfg(test)]
#[path = "transfer_panel_tests.rs"]
mod tests;
