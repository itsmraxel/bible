//! Idiomatic GPUI desktop frontend for Hephzibah Bible.
//!
//! Built directly on `gpui 0.3` + `gpui_platform 0.3` with compile-time design tokens from
//! `assets/design-tokens.json`, bundled `Literata` & `Inter` typography, and Taffy Flexbox
//! layouts — reusing `bible-core` and the app's non-UI engines untouched.

pub mod actions;
pub mod overlays;
pub mod pages;
pub mod palette;
pub mod popovers;
pub mod presenter;
pub mod primitives;
pub mod reader;
pub mod settings;
pub mod shell;
pub mod sidebar;
pub mod text_input;
pub mod theme;
