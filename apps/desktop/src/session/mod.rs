//! The session rules that do not depend on a view: one implementation for every surface that shows a session
//! (the TUI view, and the Super Agent frames through the view that hosts them). Nothing here draws or holds a
//! window; the engine's state and lifecycle rules are in `controller`, its tasks still in the view (the plan:
//! docs/specs/super-agent-s1.md 5.9).

pub(crate) mod asks;
pub(crate) mod conductor;
pub(crate) mod controller;
pub(crate) mod run;
