//! Hephzibah Bible: a fast, GPU-accelerated GPUI desktop Bible reader and live presenter.
//!
//! Environment:
//! - `BIBLE_RS_HOME` — data directory override (study database, imports, caches)
//! - `BIBLE_RS_TRACE_STARTUP=1` — print startup phase timings to stderr
//! - `BIBLE_RS_STARTUP_PROBE=1` — print startup timings as JSON after first paint and exit
//! - `BIBLE_RS_SCROLL_PROBE=1` — scroll programmatically, print frame timings as JSON, and exit
//! - `BIBLE_RS_SIDEBAR_PROBE=<n>` — toggle the sidebar n times, print frame timings as JSON, and exit
//! - `BIBLE_RS_BACKGROUND=1` — open the window without activating it (benchmarks)
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    hephzibah_bible::run()
}
