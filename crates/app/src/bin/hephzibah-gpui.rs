//! Temporary GPUI launcher binary used during milestones M1–M5 so the new GPUI frontend can be
//! built, launched, and verified side-by-side before the M6 cutover (`RUC-267`).
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    hephzibah_bible::gpui_ui::shell::run_gpui()
}
