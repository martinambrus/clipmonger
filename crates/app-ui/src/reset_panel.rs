//! "Reset to defaults" in Settings, without the drawing: the service lists
//! what a reset would change, and only a yes to that list changes anything.

use clipmonger_core::settings_transfer::{PRIVACY_LISTS, SETTINGS};
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use crate::config_model::{self, Tab};
use crate::transfer_panel::{changed_keys, unshown_keys};

/// One `config.reset` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// `None` resets everything.
    pub keys: Option<Vec<String>>,
    pub privacy_lists: bool,
    pub dry_run: bool,
    /// The list that was confirmed.
    pub digest: Option<String>,
}

impl Request {
    #[must_use]
    pub fn params(&self) -> Value {
        let mut params = json!({"privacy_lists": self.privacy_lists, "dry_run": self.dry_run});
        if let Some(digest) = &self.digest {
            params["digest"] = json!(digest);
        }
        match &self.keys {
            Some(keys) => params["keys"] = json!(keys),
            None => params["all"] = Value::Bool(true),
        }
        params
    }

    /// Whether a privacy list is among the settings asked for.
    #[must_use]
    pub fn covers_privacy_lists(&self) -> bool {
        self.keys
            .as_ref()
            .is_none_or(|keys| keys.iter().any(|key| PRIVACY_LISTS.contains(&key.as_str())))
    }
}

/// What a reset is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    Page(Tab),
}

/// The settings of one tab that a reset can change.
#[must_use]
pub fn page_keys(tab: Tab) -> Vec<String> {
    config_model::visible_rows(tab)
        .into_iter()
        .map(|index| config_model::ROWS[index].key)
        .filter(|key| SETTINGS.contains(&key.strip_suffix(".*").unwrap_or(key)))
        .map(str::to_string)
        .collect()
}

/// The confirmation under way.
#[derive(Debug, Clone, Default)]
pub struct Panel {
    pub scope: Option<Scope>,
    pub privacy_lists: bool,
    /// The call not yet answered.
    pub pending: Option<Request>,
    /// The last list the service answered with, and what it was asked.
    pub preview: Option<(Request, Value)>,
    /// How the last reset ended: the number of settings changed, or why none.
    pub outcome: Option<Result<usize, String>>,
    /// Scroll the confirmation into view at the next frame.
    pub reveal: bool,
}

impl Panel {
    fn request(&self, dry_run: bool) -> Option<Request> {
        let keys = match self.scope? {
            Scope::All => None,
            Scope::Page(tab) => Some(page_keys(tab)),
        };
        Some(Request {
            keys,
            privacy_lists: self.privacy_lists,
            dry_run,
            digest: None,
        })
    }

    /// Ask for the list of what a reset of `scope` would change.
    pub fn open(&mut self, scope: Scope) -> Option<Request> {
        *self = Self {
            scope: Some(scope),
            reveal: true,
            ..Self::default()
        };
        self.pending = self.request(true);
        self.pending.clone()
    }

    /// The privacy box changed: the list is asked for again.
    pub fn set_privacy_lists(&mut self, on: bool) -> Option<Request> {
        self.privacy_lists = on;
        self.pending = self.request(true);
        self.pending.clone()
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// The reset of the list on screen; `None` while that list is missing,
    /// out of date or empty.
    #[must_use]
    pub fn confirm_request(&self) -> Option<Request> {
        let (asked, reply) = self.preview.as_ref()?;
        let current = self.pending.is_none() && self.request(true).is_some_and(|now| now == *asked);
        let mut request = self.request(false)?;
        request.digest = reply
            .get("digest")
            .and_then(Value::as_str)
            .map(str::to_string);
        let listed = !changed_keys(Some(reply)).is_empty() && unshown_keys(Some(reply)).is_empty();
        (current && listed).then_some(request)
    }

    pub fn confirm(&mut self) -> Option<Request> {
        let request = self.confirm_request()?;
        self.pending = Some(request.clone());
        Some(request)
    }

    /// Take the answer to `request`. Returns the settings that changed.
    pub fn reply(
        &mut self,
        request: &Request,
        outcome: Result<Value, IpcError>,
    ) -> Option<Vec<String>> {
        // An answer to a list since closed or asked differently is of no use.
        // A reset that was sent happened all the same.
        let awaited = self.pending.as_ref() == Some(request);
        if !awaited && request.dry_run {
            return None;
        }
        self.pending = None;
        match outcome {
            Ok(reply) if request.dry_run => {
                self.preview = Some((request.clone(), reply));
                None
            }
            Ok(reply) => {
                let keys = changed_keys(Some(&reply));
                self.close();
                self.outcome = Some(Ok(keys.len()));
                Some(keys)
            }
            Err(error) => {
                self.close();
                self.outcome = Some(Err(error.message));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(keys: &[&str]) -> Value {
        let changes: Vec<Value> = keys.iter().map(|key| json!({"key": key})).collect();
        json!({"changes": changes, "digest": "d"})
    }

    #[test]
    fn a_page_sends_its_own_settings_and_everything_sends_all() {
        let mut panel = Panel::default();
        let page = panel.open(Scope::Page(Tab::Privacy)).unwrap();
        assert!(page.dry_run);
        let keys = page.keys.clone().unwrap();
        assert!(keys.iter().any(|key| key == "privacy.denylist"));
        assert!(keys.iter().all(|key| !key.starts_with("history.")));
        assert!(page.covers_privacy_lists());
        let popup = panel.open(Scope::Page(Tab::Popup)).unwrap();
        assert!(!popup.covers_privacy_lists());
        assert!(popup.keys.unwrap().iter().any(|key| key == "popup.keys.*"));
        assert!(
            page_keys(Tab::Startup).is_empty(),
            "start on login is this computer's"
        );
        let all = panel.open(Scope::All).unwrap();
        assert_eq!(
            all.params(),
            json!({"all": true, "privacy_lists": false, "dry_run": true})
        );
    }

    #[test]
    fn nothing_changes_without_a_yes_to_the_list_on_screen() {
        let mut panel = Panel::default();
        let preview = panel.open(Scope::All).unwrap();
        assert_eq!(panel.confirm_request(), None, "no list yet");
        assert_eq!(panel.reply(&preview, Ok(listed(&["popup.layout"]))), None);
        assert!(panel.confirm_request().is_some());

        let again = panel.set_privacy_lists(true).unwrap();
        assert_eq!(
            panel.confirm_request(),
            None,
            "the list is being asked again"
        );
        panel.reply(&preview, Ok(listed(&["popup.layout"])));
        assert_eq!(
            panel.confirm_request(),
            None,
            "a late answer is not the list"
        );
        panel.reply(&again, Ok(listed(&["popup.layout", "privacy.denylist"])));
        let confirm = panel.confirm().unwrap();
        assert_eq!(
            confirm.params(),
            json!({"all": true, "privacy_lists": true, "dry_run": false, "digest": "d"})
        );
        assert_eq!(panel.confirm(), None, "sent once");
        let changed = panel.reply(&confirm, Ok(listed(&["popup.layout"])));
        assert_eq!(changed, Some(vec!["popup.layout".to_string()]));
        assert_eq!(panel.scope, None);
        assert_eq!(panel.outcome, Some(Ok(1)));
    }

    #[test]
    fn an_empty_list_a_cancel_and_a_failure_change_nothing() {
        let mut panel = Panel::default();
        let preview = panel.open(Scope::All).unwrap();
        panel.reply(&preview, Ok(listed(&[])));
        assert_eq!(panel.confirm_request(), None);
        panel.close();
        assert_eq!(panel.confirm_request(), None);
        assert_eq!(panel.reply(&preview, Ok(listed(&["popup.layout"]))), None);
        assert_eq!(panel.scope, None);

        let preview = panel.open(Scope::All).unwrap();
        let error = IpcError::new("backend", "refused".to_string());
        assert_eq!(panel.reply(&preview, Err(error)), None);
        assert_eq!(panel.outcome, Some(Err("refused".to_string())));
    }
}
