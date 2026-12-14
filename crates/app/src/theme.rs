//! Pure-Rust theme and accent identifiers shared by settings persistence and the GPUI theme layer.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Theme {
    #[default]
    Light,
    Sepia,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::Light, Theme::Sepia, Theme::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Theme::Light => "Light",
            Theme::Sepia => "Sepia",
            Theme::Dark => "Dark",
        }
    }

    pub fn next(self) -> Theme {
        match self {
            Theme::Light => Theme::Sepia,
            Theme::Sepia => Theme::Dark,
            Theme::Dark => Theme::Light,
        }
    }

    pub fn is_dark(self) -> bool {
        self == Theme::Dark
    }
}

/// Accent colours (Settings › Appearance): Ink is the design's own; the others replace the accent
/// roles (accent, its soft tint, selection and focus) in every theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Accent {
    #[default]
    Ink,
    Oxblood,
    Forest,
    Plum,
    Graphite,
}

impl Accent {
    pub const ALL: [Accent; 5] =
        [Accent::Ink, Accent::Oxblood, Accent::Forest, Accent::Plum, Accent::Graphite];

    pub fn label(self) -> &'static str {
        match self {
            Accent::Ink => "Ink",
            Accent::Oxblood => "Oxblood",
            Accent::Forest => "Forest",
            Accent::Plum => "Plum",
            Accent::Graphite => "Graphite",
        }
    }
}

static ACTIVE_ACCENT: AtomicU8 = AtomicU8::new(0);

/// Sets the active application accent colour.
pub fn set_accent(accent: Accent) {
    ACTIVE_ACCENT.store(accent as u8, Ordering::Relaxed);
}

/// Returns the active application accent colour.
pub fn accent() -> Accent {
    Accent::ALL.get(ACTIVE_ACCENT.load(Ordering::Relaxed) as usize).copied().unwrap_or(Accent::Ink)
}
