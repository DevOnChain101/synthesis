//! UI-agnostic view models: typed state and pure reducers over the event stream
//! (`synthesis-events`) and the session store, shared by the CLI and the desktop app.
//! No terminal, no GPUI, no drawing: colours, layout and ANSI stay in the front ends.
//!
//! [`state::ViewState`] is the entry point; the other modules are the panels it holds.

pub mod activity;
pub mod agent;
pub mod codeblock;
pub mod conductor;
pub mod convo;
pub mod lifecycle;
pub mod model;
pub mod outcomes;
pub mod project;
pub mod pulse;
pub mod running;
pub mod sessions;
pub mod state;
pub mod status;
pub mod text;
pub mod toolview;
pub mod topology;
pub mod usage;
pub mod welcome;
pub mod workspaces;
