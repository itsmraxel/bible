//! Pure-Rust reader typography and layout mode settings persisted in `study.sqlite`.

use serde::{Deserialize, Serialize};

use crate::gpui_ui::theme::reading;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Mode {
    /// Verses flow inside paragraphs, numbers as superscripts.
    #[default]
    Paragraph,
    /// Each verse starts on its own line with its number in the margin.
    VersePerLine,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Typography {
    pub size: f32,
    pub line_height: f32,
    pub mode: Mode,
    pub red_letters: bool,
    pub justify: bool,
    pub verse_numbers: bool,
    pub headings: bool,
    /// Maximum text measure in ems.
    pub measure: f32,
    /// Focus mode: the chapter's head is one quiet line ("JOHN 15 · KJV").
    #[serde(skip)]
    pub quiet_head: bool,
}

impl Default for Typography {
    fn default() -> Self {
        Self {
            size: reading::SIZE_DEFAULT,
            line_height: reading::LINE_HEIGHT_RATIO,
            mode: Mode::Paragraph,
            red_letters: true,
            justify: false,
            verse_numbers: true,
            headings: true,
            measure: reading::MEASURE / reading::SIZE_DEFAULT,
            quiet_head: false,
        }
    }
}
