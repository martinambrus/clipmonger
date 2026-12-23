//! Which of a program's copies the per-program rules let through. Rules only
//! ever remove: the denylist, private markers, strict mode and the global
//! never-store patterns are checked on their own.

use clipmonger_core::config::{format_class, ProgramRule};

use crate::paste_policy::normalized_app;

/// Why the rules refuse a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A rule stores nothing for this program.
    Rule,
    /// Only listed programs are stored, and this one is not.
    AllowList,
}

impl Refusal {
    /// The reason reported in the daemon's status.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::AllowList => "allow_list",
        }
    }
}

/// What the rules take away from one copy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureDecision {
    /// The whole copy is refused.
    pub refusal: Option<Refusal>,
    /// The refusal is a rule's that names the program.
    pub named_refusal: bool,
    /// Format classes to leave out.
    pub skip: Vec<&'static str>,
    /// One of the rules leaving formats out names the program.
    pub named_skip: bool,
    /// Never-store patterns, one list per matched rule that has any.
    pub patterns: Vec<Vec<String>>,
}

impl CaptureDecision {
    /// Whether the format `mime` is one to leave out.
    #[must_use]
    pub fn skips(&self, mime: &str) -> bool {
        format_class(mime).is_some_and(|class| self.skip.contains(&class))
    }
}

/// A Windows program is also known by the file name of its full path.
fn file_name(id: &str) -> Option<&str> {
    id.rsplit_once('\\').map(|(_, name)| name)
}

fn matches(rule: &ProgramRule, ids: &[&str]) -> bool {
    let app = rule.app.trim();
    if app == "*" {
        return true;
    }
    let app = normalized_app(app);
    ids.iter().any(|id| {
        !id.trim().is_empty()
            && (normalized_app(id) == app
                || file_name(id).is_some_and(|name| normalized_app(name) == app))
    })
}

/// Decide for a copy made from `windows`, each a set of program identities:
/// GNOME can name two windows, and an unknown program is an empty set, which
/// only `*` matches. The first matching rule in list order decides for each
/// window, and the windows add up to the most restrictive result. With
/// `only_listed`, every window also needs a rule that names its program.
#[must_use]
pub fn decide(rules: &[ProgramRule], only_listed: bool, windows: &[Vec<&str>]) -> CaptureDecision {
    let mut decision = CaptureDecision::default();
    let unknown = [Vec::new()];
    let windows = if windows.is_empty() {
        &unknown[..]
    } else {
        windows
    };
    for ids in windows {
        let listed = rules
            .iter()
            .any(|rule| rule.app.trim() != "*" && matches(rule, ids));
        if only_listed && !listed {
            decision.refusal.get_or_insert(Refusal::AllowList);
        }
        let Some(rule) = rules.iter().find(|rule| matches(rule, ids)) else {
            continue;
        };
        if !rule.store {
            decision.refusal = Some(Refusal::Rule);
            decision.named_refusal |= rule.app.trim() != "*";
        }
        for class in &rule.skip {
            if !decision.skip.contains(class) {
                decision.skip.push(class);
            }
        }
        decision.named_skip |= !rule.skip.is_empty() && rule.app.trim() != "*";
        if !rule.ignore_patterns.is_empty() && !decision.patterns.contains(&rule.ignore_patterns) {
            decision.patterns.push(rule.ignore_patterns.clone());
        }
    }
    decision
}

#[cfg(test)]
#[path = "capture_rules_allow_tests.rs"]
mod allow_tests;
#[cfg(test)]
#[path = "capture_rules_skip_tests.rs"]
mod skip_tests;
#[cfg(test)]
#[path = "capture_rules_tests.rs"]
mod tests;
