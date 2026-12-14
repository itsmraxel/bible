//! Pure-Rust Share Verse Card preferences persisted in `Settings`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum CardStyle {
    Paper,
    #[default]
    Sepia,
    Night,
    Ink,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Shape {
    Square,
    #[default]
    Portrait,
    Wide,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum CopyFormat {
    Plain,
    #[default]
    WithReference,
    Markdown,
}

/// Share card choices persisted between sessions in `Settings`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareOptions {
    pub style: CardStyle,
    pub shape: Shape,
    pub reference: bool,
    pub translation: bool,
    pub red_letters: bool,
    pub copy: CopyFormat,
}

impl Default for ShareOptions {
    fn default() -> Self {
        Self {
            style: CardStyle::Sepia,
            shape: Shape::Portrait,
            reference: true,
            translation: true,
            red_letters: false,
            copy: CopyFormat::WithReference,
        }
    }
}
