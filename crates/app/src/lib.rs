//! Hephzibah Bible desktop library (GPUI frontend + local study, STT, semantic, and sermon engines).

pub mod actions;
pub mod app;
pub mod cli;
pub mod deep_link;
pub mod gpui_ui;
pub mod keymap;
pub mod motion;
pub mod pages;
pub mod platform;
pub mod presenter;
pub mod probe;
pub mod reader;
pub mod reading;
pub mod semantic;
pub mod sermon;
pub mod share_sheet;
pub mod sidebar;
pub mod stt;
pub mod theme;
pub mod time;
pub mod updater;

use std::path::PathBuf;
use std::time::Instant;

pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("BIBLE_RS_HOME") {
        return PathBuf::from(d);
    }
    let base = dirs::data_dir().unwrap_or_else(std::env::temp_dir);
    let new_dir = base.join("hephzibah-bible");
    let legacy_dir = base.join("bible-rs");
    if !new_dir.exists() && legacy_dir.exists() {
        return legacy_dir;
    }
    new_dir
}

/// `BIBLE_RS_OFFSCREEN=1`: headless rendering / probe mode without interactive onboarding.
pub fn offscreen() -> bool {
    std::env::var_os("BIBLE_RS_OFFSCREEN").is_some()
}

/// The startup, scroll and sidebar probes (`scripts/bench-startup.sh`, `scripts/bench-sidebar.sh`)
/// measure the reader directly, so they skip first-launch screens and updater checks.
pub fn probing() -> bool {
    std::env::var_os("BIBLE_RS_STARTUP_PROBE").is_some()
        || std::env::var_os("BIBLE_RS_SCROLL_PROBE").is_some()
        || std::env::var_os("BIBLE_RS_SIDEBAR_PROBE").is_some()
}

/// `BIBLE_RS_TRACE_STARTUP=1` prints the time of each startup phase to stderr.
pub fn trace(t0: Instant, what: &str) {
    if std::env::var_os("BIBLE_RS_TRACE_STARTUP").is_some() {
        eprintln!("{:>8.2} ms  {what}", t0.elapsed().as_secs_f64() * 1000.0);
    }
}

/// On Windows, attaches the parent shell's console when CLI subcommands are invoked.
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    // SAFETY: Win32 console attachment calls with valid constants.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Launches Hephzibah Bible (CLI passthrough or GPUI desktop application).
pub fn run() -> anyhow::Result<()> {
    #[cfg(windows)]
    if std::env::args().nth(1).is_some() {
        attach_console();
    }
    gpui_ui::shell::run_gpui()
}
