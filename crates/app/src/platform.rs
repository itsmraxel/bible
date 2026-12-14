//! Words that differ between systems: what the computer is called, its file browser, where API
//! keys are kept. The macOS words are the design's.

/// "this Mac" ("this PC" on Windows), as a literal for `concat!`.
#[allow(unused_macros)]
#[cfg(target_os = "macos")]
macro_rules! this_computer {
    () => {
        "this Mac"
    };
}
#[allow(unused_macros)]
#[cfg(windows)]
macro_rules! this_computer {
    () => {
        "this PC"
    };
}
#[allow(unused_macros)]
#[cfg(not(any(target_os = "macos", windows)))]
macro_rules! this_computer {
    () => {
        "this computer"
    };
}
#[allow(unused_imports)]
pub(crate) use this_computer;

/// The button that opens the data folder.
pub const SHOW_IN_FILE_BROWSER: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else if cfg!(windows) {
    "Show in Explorer"
} else {
    "Show in Folder"
};

/// Where an online translation's API key is kept, in its row of the Translations page.
pub const KEY_SAVED: &str = if cfg!(windows) {
    "key in Credential Manager"
} else {
    "key saved"
};

/// Application display name shown in window titles, menus, About, and onboarding.
pub const APP_NAME: &str = "Hephzibah Bible";

/// The About pane's line under the version.
pub const TAGLINE: &str = if cfg!(target_os = "macos") {
    "A fast, brutally simple Bible reader and live presenter for the Mac."
} else if cfg!(windows) {
    "A fast, brutally simple Bible reader and live presenter for Windows."
} else {
    "A fast, brutally simple Bible reader and live presenter."
};
