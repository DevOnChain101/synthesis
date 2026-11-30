//! Credential resolution (docs/specs/config.md §5, §8; ADR-011 and amendment 1). Read-only: this
//! crate never writes credentials. Port of the read side of Node `auth.js`.

use crate::env::Env;
use crate::provider::{ApiKey, Protocol, Provider};
use serde_json::Value;
use std::borrow::Cow;
use std::path::Path;
use synthesis_secrets::{Binding, ReadError, Secrets};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// API key (`x-api-key` for Anthropic, Bearer for OpenAI).
    Api,
    /// Bearer-style token for a compatible gateway.
    Token,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    pub kind: CredentialKind,
    pub secret: String,
    /// e.g. `env SYNT_AUTH_TOKEN`, `config {env:X}`, `config inline`, `saved key (..)`, `auth.json`.
    pub source: String,
}

impl Credential {
    pub fn masked(&self) -> String {
        // not a character of a saved key: only the last four are ever shown, from the index
        if self.source.starts_with("saved key") {
            return "\u{2026}".into();
        }
        mask(&self.secret)
    }
}

// Secrets must not reach logs or events: Debug shows the masked value only.
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("kind", &self.kind)
            .field("secret", &self.masked())
            .field("source", &self.source)
            .finish()
    }
}

/// `abcd…wxyz` for values of 16+ chars; shorter ones show no characters at all.
pub fn mask(value: &str) -> String {
    let c: Vec<char> = value.chars().collect();
    match c.len() {
        0 => String::new(),
        1..=15 => "…".into(),
        n => format!(
            "{}…{}",
            c[..4].iter().collect::<String>(),
            c[n - 4..].iter().collect::<String>()
        ),
    }
}

/// Tier 1: `SYNT_AUTH_TOKEN` / `SYNT_API_KEY`, only for the `SYNT_PROVIDER` id
/// (default `anthropic`, case-insensitive). The token wins.
pub fn env_credential(id: &str, env: &Env) -> Option<Credential> {
    let target = env.get_nonempty("SYNT_PROVIDER").unwrap_or("anthropic");
    if id.to_lowercase() != target.to_lowercase() {
        return None;
    }
    let mk = |kind, name: &str| {
        env.get_nonempty(name).map(|v| Credential {
            kind,
            secret: v.to_string(),
            source: format!("env {name}"),
        })
    };
    mk(CredentialKind::Token, "SYNT_AUTH_TOKEN").or_else(|| mk(CredentialKind::Api, "SYNT_API_KEY"))
}

/// `SYNT_API_KEY` / `SYNT_AUTH_TOKEN` go to the provider named by `SYNT_PROVIDER`. When that is only the
/// implicit default (`anthropic`, `SYNT_PROVIDER` unset), the provider must still point at the vendor (no
/// `baseURL`, the vendor's host, or the `SYNT_BASE_URL` the user set): a `synt.json` entry that re-uses the
/// id with another URL would otherwise receive a key meant for the vendor.
fn env_may_target(provider: Option<&Provider>, env: &Env) -> bool {
    if env.get_nonempty("SYNT_PROVIDER").is_some() {
        return true;
    }
    let Some(url) = provider.and_then(|p| p.base_url.as_deref()) else {
        return true;
    };
    if env.get_nonempty("SYNT_BASE_URL") == Some(url) {
        return true;
    }
    url::Url::parse(url).ok().is_some_and(|u| {
        u.scheme() == "https"
            && u.host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("api.anthropic.com"))
    })
}

/// Why `SYNT_API_KEY` / `SYNT_AUTH_TOKEN` were not used for a provider they name by default.
pub const ENV_CREDENTIAL_BLOCKED: &str = "SYNT_API_KEY is only sent to the vendor URL; set SYNT_PROVIDER=<id> or SYNT_BASE_URL, or use a {env:NAME} apiKey";

/// True when the flat env credential exists for `id` but [`resolve_credential`] withholds it (see above).
pub fn env_credential_blocked(id: &str, provider: Option<&Provider>, env: &Env) -> bool {
    env_credential(id, env).is_some() && !env_may_target(provider, env)
}

/// Tier 3: legacy `<synthesis_home>/auth.json` written by the Node CLI. Read-only.
pub fn file_credential(id: &str, synthesis_home: &Path) -> Option<Credential> {
    let data: Value =
        serde_json::from_slice(&std::fs::read(synthesis_home.join("auth.json")).ok()?).ok()?;
    let entry = data.get(id)?;
    let text = |k: &str| {
        entry
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let mk = |kind, secret: &str| Credential {
        kind,
        secret: secret.to_string(),
        source: "auth.json".into(),
    };
    if entry.get("type").and_then(Value::as_str) == Some("token")
        && let Some(t) = text("token")
    {
        return Some(mk(CredentialKind::Token, t));
    }
    text("key").map(|k| mk(CredentialKind::Api, k))
}

/// The address a provider uses when it configures no `baseURL`.
pub fn vendor_base_url(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Anthropic => "https://api.anthropic.com",
        Protocol::OpenAi => "https://api.openai.com/v1",
    }
}

/// What a saved key must have been saved for to be sent by the provider `id` as it is configured
/// now (after every layer and `SYNT_BASE_URL`).
pub fn provider_binding(id: &str, p: &Provider) -> Binding {
    let url = p
        .base_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| vendor_base_url(p.protocol));
    // the spelling the settings form stores
    let url = url::Url::parse(url).map_or_else(|_| url.to_string(), |u| u.to_string());
    Binding::provider(id, &url, p.protocol.as_str())
}

/// The name in a `{secret:NAME}` source.
pub fn secret_name(source: &str) -> Option<&str> {
    source.strip_prefix("{secret:")?.strip_suffix('}')
}

/// The saved key a provider refers to: the field has a `{secret:}` source and no value.
pub fn saved_ref(p: &Provider) -> Option<(CredentialKind, &str)> {
    fn name(s: &Option<String>) -> Option<&str> {
        s.as_deref().and_then(secret_name)
    }
    if p.auth_token.is_none()
        && let Some(n) = name(&p.auth_token_source)
    {
        return Some((CredentialKind::Token, n));
    }
    if p.api_key.is_none()
        && let Some(n) = name(&p.api_key_source)
    {
        return Some((CredentialKind::Api, n));
    }
    None
}

/// `p` with the values of its saved headers read in, each only if it was saved for the address
/// and protocol `p` has now. A header the environment already set keeps the environment's value.
/// One that cannot be read is an error: no request goes out without it. Blocking like
/// [`try_credential`].
pub fn with_saved_headers<'a>(
    id: &str,
    p: &'a Provider,
    secrets: &Secrets,
) -> Result<Cow<'a, Provider>, ReadError> {
    let Some(saved) = &p.saved_headers else {
        return Ok(Cow::Borrowed(p));
    };
    let mut out = p.clone();
    let headers = out.headers.get_or_insert_with(Default::default);
    for (header, name) in saved {
        if headers.keys().any(|k| k.eq_ignore_ascii_case(header)) {
            continue;
        }
        let (value, _) = secrets.read(name, &provider_binding(id, p))?;
        headers.insert(header.clone(), value.expose().to_string());
    }
    Ok(Cow::Owned(out))
}

/// env (gated to `SYNT_PROVIDER`) > provider config `authToken`/`apiKey` (already
/// substituted, or the saved key it refers to) > legacy `auth.json`. A saved key that cannot be
/// used is an error: nothing else is sent in its place.
pub fn try_credential(
    id: &str,
    provider: Option<&Provider>,
    secrets: &Secrets,
    env: &Env,
) -> Result<Option<Credential>, ReadError> {
    if let Some(c) = env_credential(id, env).filter(|_| env_may_target(provider, env)) {
        return Ok(Some(c));
    }
    if let Some(p) = provider {
        let src = |s: &Option<String>| format!("config {}", s.as_deref().unwrap_or("inline"));
        if let Some(t) = p.auth_token.as_deref().filter(|t| !t.is_empty()) {
            return Ok(Some(Credential {
                kind: CredentialKind::Token,
                secret: t.into(),
                source: src(&p.auth_token_source),
            }));
        }
        let saved = saved_ref(p);
        let read = |kind, name: &str| {
            let (v, backend) = secrets.read(name, &provider_binding(id, p))?;
            Ok(Some(Credential {
                kind,
                secret: v.expose().to_string(),
                source: format!("saved key ({})", backend.label()),
            }))
        };
        if let Some((CredentialKind::Token, n)) = saved {
            return read(CredentialKind::Token, n);
        }
        if let Some(ApiKey::Value(k)) = p
            .api_key
            .as_ref()
            .filter(|k| !matches!(k, ApiKey::Value(v) if v.is_empty()))
        {
            return Ok(Some(Credential {
                kind: CredentialKind::Api,
                secret: k.clone(),
                source: src(&p.api_key_source),
            }));
        }
        if let Some((kind, n)) = saved {
            return read(kind, n);
        }
    }
    Ok(file_credential(id, secrets.home()))
}

/// [`try_credential`] with this computer's store; `None` when there is no usable credential.
/// Blocking (the OS store may show a prompt).
pub fn resolve_credential(
    id: &str,
    provider: Option<&Provider>,
    synthesis_home: &Path,
    env: &Env,
) -> Option<Credential> {
    try_credential(id, provider, &Secrets::open(synthesis_home), env)
        .ok()
        .flatten()
}
