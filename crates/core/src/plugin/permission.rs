//! What a plugin may ask the daemon for.

/// One capability of a plugin's manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    ClipsRead,
    ClipsWrite,
    PasteExecute,
    EventsCapture,
    UiContribute,
    ConfigRead,
}

impl Permission {
    pub const ALL: [Self; 6] = [
        Self::ClipsRead,
        Self::ClipsWrite,
        Self::PasteExecute,
        Self::EventsCapture,
        Self::UiContribute,
        Self::ConfigRead,
    ];

    /// The name in a manifest.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::ClipsRead => "clips.read",
            Self::ClipsWrite => "clips.write",
            Self::PasteExecute => "paste.execute",
            Self::EventsCapture => "events.capture",
            Self::UiContribute => "ui.contribute",
            Self::ConfigRead => "config.read",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|one| one.name() == name)
    }
}
