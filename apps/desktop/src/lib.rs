//! Synthesis desktop app (docs/specs/desktop.md). Everything except `ui` painting is plain Rust and
//! unit-tested without a window.

pub mod app_menu;
pub mod approvals;
pub mod brand;
pub mod clean;
pub mod close_ws;
pub mod doctor_ui;
pub mod engine;
pub mod fmt;
pub mod folder;
pub mod git_head;
pub mod handoff;
pub mod last_session;
pub mod live;
pub mod memory_ui;
pub mod menu;
pub mod models;
pub mod perf;
pub mod remote;
pub mod reveal;
pub mod rewind;
pub mod send_pick;
mod session;
pub mod session_warn;
pub mod settings_view;
pub mod superagent;
pub mod term;
#[cfg(test)]
mod text_test;
pub mod theme;
pub mod trace;
pub mod tui_view;
pub mod ui;
pub mod widgets;
pub mod wsl;
