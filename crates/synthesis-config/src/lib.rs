//! Layered configuration, `config.json/v1` validation and credential resolution
//! (docs/specs/config.md). Faithful port of Node `config.js`, `configschema.js`,
//! `providercfg.js` and the read side of `auth.js`.
//!
//! Policy: only `SYNT_*` environment variables are read for layering and credentials. This crate
//! writes no credential; `{secret:NAME}` keys the person saved from the desktop Settings are read
//! through `synthesis-secrets`.

mod auth;
mod config;
mod env;
mod json;
mod provider;
mod schema;
mod secretfile;
mod text;

pub use auth::*;
pub use config::*;
pub use env::*;
pub use provider::*;
pub use schema::*;
pub use secretfile::*;
/// The saved-key store (`{secret:NAME}`), for callers that save or show keys.
pub use synthesis_secrets as secrets;
pub use text::is_invisible_or_blank;
