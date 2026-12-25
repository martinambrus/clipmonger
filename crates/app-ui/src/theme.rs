//! The looks `ui.theme.mode` can name.

/// The saved theme mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    /// Dark or light, as the operating system says.
    System,
    /// Also what a missing or unknown mode means.
    #[default]
    Dark,
    Light,
    /// Dark, with every text at least 7:1 against its background.
    Contrast,
}

impl ThemeMode {
    /// In the order Settings offers them.
    pub const ALL: [Self; 4] = [Self::System, Self::Dark, Self::Light, Self::Contrast];

    /// The mode a saved `mode` value names.
    #[must_use]
    pub fn from_saved(mode: Option<&str>) -> Self {
        Self::ALL
            .into_iter()
            .find(|known| mode == Some(known.saved()))
            .unwrap_or_default()
    }

    /// The value written to `ui.theme.mode`.
    #[must_use]
    pub fn saved(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Contrast => "contrast",
        }
    }

    /// The text id of its name in Settings.
    #[must_use]
    pub fn label_id(self) -> &'static str {
        match self {
            Self::System => "config.theme_system",
            Self::Dark => "config.theme_dark",
            Self::Light => "config.theme_light",
            Self::Contrast => "config.theme_contrast",
        }
    }
}
