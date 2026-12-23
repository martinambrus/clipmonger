//! Which identity the Windows tray icon takes, and how the shell is told
//! which icon a balloon belongs to.
//!
//! Windows keys the user's "always show" choice on the icon's GUID, so the
//! GUID is used whenever no live process has it. The Win32 calls are in
//! `windows_notice`.

/// Whether this process got the tray GUID for itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// No live process had it.
    Ours,
    /// Another live process of this executable has it.
    Theirs,
    /// The claim could not be made, so nobody can tell.
    Unknown,
}

/// What the shell knows an icon by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    Guid,
    /// The icon's window and number.
    WindowAndId,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// Delete the GUID's icon first: a killed process leaves it registered,
    /// and the shell refuses to add a second one.
    pub delete_stale: bool,
    /// Identities to try, the preferred one first.
    pub attempts: &'static [Identity],
}

#[must_use]
pub fn plan(claim: Claim) -> Plan {
    const PREFER_GUID: &[Identity] = &[Identity::Guid, Identity::WindowAndId];
    Plan {
        delete_stale: claim == Claim::Ours,
        attempts: if claim == Claim::Theirs {
            &[Identity::WindowAndId]
        } else {
            PREFER_GUID
        },
    }
}

/// The first icon the shell accepted. When it accepted none (no taskbar yet,
/// early in a login) the first one built is kept: it adds itself when the
/// taskbar appears.
pub fn build_first<T>(
    attempts: &[Identity],
    mut build: impl FnMut(Identity) -> Option<T>,
    mut registered: impl FnMut(&T) -> bool,
) -> Option<(Identity, T)> {
    let mut kept = None;
    for &identity in attempts {
        let Some(icon) = build(identity) else {
            continue;
        };
        if registered(&icon) {
            return Some((identity, icon));
        }
        kept.get_or_insert((identity, icon));
    }
    kept
}

/// How a balloon names the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Address {
    Guid,
    /// Number of the icon on its window.
    Id(u32),
}

/// Addresses to try until the shell accepts one. tray-icon does not expose
/// an icon's number, but hands them out from a counter starting at 1 and
/// gives each icon a window of its own, so only the right number is accepted.
pub fn addresses(identity: Identity) -> impl Iterator<Item = Address> {
    let (guid, numbers) = match identity {
        Identity::Guid => (Some(Address::Guid), 0),
        Identity::WindowAndId => (None, 16),
    };
    guid.into_iter().chain((1..=numbers).map(Address::Id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_free_guid_is_cleared_of_a_dead_icon_and_used() {
        let plan = plan(Claim::Ours);
        assert!(plan.delete_stale);
        assert_eq!(plan.attempts, [Identity::Guid, Identity::WindowAndId]);
    }

    #[test]
    fn a_live_owner_keeps_its_icon() {
        let plan = plan(Claim::Theirs);
        assert!(!plan.delete_stale);
        assert_eq!(plan.attempts, [Identity::WindowAndId]);
    }

    #[test]
    fn a_failed_claim_deletes_nothing_and_still_makes_an_icon() {
        let plan = plan(Claim::Unknown);
        assert!(!plan.delete_stale);
        assert_eq!(plan.attempts, [Identity::Guid, Identity::WindowAndId]);
    }

    #[test]
    fn a_refused_guid_falls_back_to_an_icon_without_it() {
        let built = build_first(plan(Claim::Ours).attempts, Some, |icon| {
            *icon == Identity::WindowAndId
        });
        assert_eq!(built, Some((Identity::WindowAndId, Identity::WindowAndId)));
    }

    #[test]
    fn an_accepted_guid_builds_no_second_icon() {
        let mut asked = Vec::new();
        let built = build_first(
            plan(Claim::Ours).attempts,
            |identity| {
                asked.push(identity);
                Some(())
            },
            |()| true,
        );
        assert_eq!(built, Some((Identity::Guid, ())));
        assert_eq!(asked, [Identity::Guid]);
    }

    #[test]
    fn without_a_taskbar_the_guid_icon_is_kept() {
        let built = build_first(plan(Claim::Ours).attempts, Some, |_| false);
        assert_eq!(built, Some((Identity::Guid, Identity::Guid)));
    }

    #[test]
    fn a_notice_names_the_icon_the_process_has() {
        assert_eq!(
            addresses(Identity::Guid).collect::<Vec<_>>(),
            [Address::Guid]
        );
        let plain: Vec<_> = addresses(Identity::WindowAndId).collect();
        assert!(!plain.contains(&Address::Guid));
        // Two builds, two numbers each.
        assert!((1..=4).all(|id| plain.contains(&Address::Id(id))));
    }
}
