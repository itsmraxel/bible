//! Sidebar book-grouping preference shared between settings persistence and the GPUI Sidebar.

use serde::{Deserialize, Serialize};

/// How the Books list groups the 66 books in the Sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BookGrouping {
    /// Old Testament / New Testament.
    #[default]
    Testament,
    /// Canon sections (Law, History, Poetry, Prophets, Gospels, Letters…).
    Section,
}

impl BookGrouping {
    pub const ALL: [Self; 2] = [Self::Testament, Self::Section];

    pub fn label(self) -> &'static str {
        match self {
            Self::Testament => "Testaments",
            Self::Section => "Sections",
        }
    }
}
