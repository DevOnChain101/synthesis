//! The session rules that do not depend on a view: one implementation for every surface that shows a session
//! (the TUI view, and the Super Agent frames through the view that hosts them). Nothing here draws or holds a
//! window; the plan to move the engine lifecycle here too is docs/specs/super-agent-s1.md 5.9.

pub(crate) mod asks;
pub(crate) mod conductor;
pub(crate) mod run;
