//! The MCP servers of the USER `synt.json` as the desktop Settings edits them, and the keys saved
//! with them (docs/specs/settings-ui.md 4.4, ADR-011 amendment 1). Only the person's click calls
//! the writers here: no protocol method, tool or project file reaches them.
//!
//! A pasted value is stored in the key store and `synt.json` holds `{secret:mcp/<server>/...}`.
//! Each stored value is bound to the server's name and a digest of what it runs or calls
//! (transport, command, arguments, URL and the plain env values and headers): after a change of
//! any of them it is not used until it is entered again.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use synthesis_config::secrets::{
    Binding, MIN_SECRET, SecretText, Secrets, SetError, mcp_name, reference, valid_name,
};
use synthesis_config::{SCHEMA_V1, secret_name, validate_versioned_config};
use synthesis_harness::sanitize_for_display as san;
use synthesis_mcp::{McpServerConfig, from_claude_shape, valid_server_name};

use crate::mcp::{AddArgs, ScopeArg, entry, is_ref_name};

/// What the editor holds; every field is the text as typed.
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    pub name: String,
    /// `stdio`, `http` or `sse`.
    pub transport: String,
    pub command: String,
    /// One argument per line, taken as it is (spaces included).
    pub args: String,
    pub url: String,
    /// One `NAME=value` per line (stdio). No credential: values are `${VAR}` or harmless text.
    pub env: String,
    /// One `Name: value` per line (http, sse), with the same rule.
    pub headers: String,
    /// The env names (stdio) or header names (http, sse) whose value is saved in the key store.
    pub saved: Vec<String>,
    pub enabled: bool,
}

impl Default for Form {
    fn default() -> Self {
        Form {
            name: String::new(),
            transport: "stdio".into(),
            command: String::new(),
            args: String::new(),
            url: String::new(),
            env: String::new(),
            headers: String::new(),
            saved: vec![],
            enabled: true,
        }
    }
}

impl Form {
    fn stdio(&self) -> bool {
        self.transport == "stdio"
    }
}

/// A value the person pasted for the env name or header `key`.
#[derive(Clone, Debug)]
pub struct Pasted {
    pub key: String,
    pub value: SecretText,
}

/// A server of the user file.
#[derive(Clone, Debug)]
pub struct Server {
    pub name: String,
    /// The entry as the file holds it.
    pub entry: Value,
    /// `None`: written by hand in a shape the editor does not rewrite.
    pub form: Option<Form>,
    pub enabled: bool,
    /// Saved values the entry refers to, by env or header name, with whether they still fit it.
    pub saved: Vec<(String, bool)>,
}

/// The binding the saved values of `s` must carry.
pub fn binding_of(s: &McpServerConfig) -> Binding {
    let plain = |m: &BTreeMap<String, String>| {
        m.iter()
            .filter(|(_, v)| secret_name(v).is_none())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let def = json!([
        s.transport.map(|t| t.as_str()),
        s.command,
        s.args,
        s.url,
        plain(&s.env),
        plain(&s.headers)
    ]);
    let digest: String = Sha256::digest(def.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Binding::mcp(&s.name, &digest)
}

/// Whether an env value or header of `s` is a saved key.
pub fn refers_to_saved(s: &McpServerConfig) -> bool {
    s.env
        .values()
        .chain(s.headers.values())
        .any(|v| v.starts_with("{secret:"))
}

/// Why saved values cannot be sent to what `s` runs or calls.
fn unsendable(s: &McpServerConfig) -> Option<&'static str> {
    // `${VAR}` is filled at the start: the binding would not say where the value goes
    if s.command
        .iter()
        .chain(s.url.iter())
        .chain(&s.args)
        .any(|v| v.contains("${"))
    {
        return Some("a server with saved keys cannot use ${VAR} in its command, arguments or URL");
    }
    // `./server` would be another file in every project
    if s.command
        .as_deref()
        .is_some_and(|c| c.contains(['/', '\\']) && !Path::new(c).is_absolute())
    {
        return Some(
            "a server with saved keys needs a program name or an absolute path, not a relative one",
        );
    }
    let url = s.url.as_deref()?;
    let local = url::Url::parse(url).ok().is_some_and(|u| {
        u.scheme() == "https"
            || u.scheme() == "wss"
            || matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    });
    (!local).then_some("a saved key is only sent over https (or to this computer)")
}

/// Moves the references of `s` into its saved maps, with the values the store holds for exactly
/// this definition. Returns the values (and the token of a `Bearer` header) for the redactor.
pub fn fill(s: &mut McpServerConfig, secrets: &Secrets) -> Result<Vec<String>, String> {
    if !matches!(s.scope.as_deref(), Some("user" | "local" | "synthesis")) {
        return Err("a project file cannot use a saved key".into());
    }
    if let Some(why) = unsendable(s) {
        return Err(why.into());
    }
    let bind = binding_of(s);
    let mut values = vec![];
    for header in [false, true] {
        let map = if header { &s.headers } else { &s.env };
        let refs: Vec<(String, String)> = map
            .iter()
            .filter(|(_, v)| v.starts_with("{secret:"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (key, v) in refs {
            let name = mcp_name(&s.name, header, &key);
            if v != reference(&name) {
                return Err(format!(
                    "{}: it refers to the saved key of something else",
                    san(&key)
                ));
            }
            let (value, _) = secrets.read(&name, &bind).map_err(|e| match e {
                synthesis_config::secrets::ReadError::Binding => format!(
                    "{}: the saved key belongs to another command or address; enter it again in Settings > MCP",
                    san(&key)
                ),
                other => format!("{}: {other}", san(&key)),
            })?;
            values.extend(crate::saved_keys::forms(value.expose()).map(String::from));
            let (from, to) = if header {
                (&mut s.headers, &mut s.saved_headers)
            } else {
                (&mut s.env, &mut s.saved_env)
            };
            from.remove(&key);
            to.insert(key, value.expose().to_string());
        }
    }
    Ok(values)
}

fn lines(text: &str) -> impl Iterator<Item = String> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
}

/// The `synt.json` entry of the form, after the guards of `synt mcp add` (no literal credential
/// anywhere) with a reference for every saved or pasted value.
pub fn entry_of(form: &Form, pasted: &[Pasted]) -> Result<Value, String> {
    let name = form.name.trim();
    if !valid_server_name(name) {
        return Err("name: 1-64 of A-Z a-z 0-9 _ . - (no double underscore)".into());
    }
    let stdio = form.stdio();
    let command = form.command.trim();
    if stdio && command.is_empty() {
        return Err("command: it is empty".into());
    }
    if !stdio && form.url.trim().is_empty() {
        return Err("url: it is empty".into());
    }
    let (env, header) = if stdio {
        (lines(&form.env).collect(), vec![])
    } else {
        (vec![], lines(&form.headers).collect())
    };
    let mut e = entry(&AddArgs {
        name: name.into(),
        scope: ScopeArg::User,
        url: (!stdio).then(|| form.url.trim().to_string()),
        transport: if stdio {
            "http".into()
        } else {
            form.transport.clone()
        },
        env,
        header,
        cwd: None,
        force: true,
        command: if stdio {
            std::iter::once(command.to_string())
                .chain(lines(&form.args))
                .collect()
        } else {
            vec![]
        },
    })?;
    let field = if stdio { "env" } else { "headers" };
    if e[field].as_object().is_some_and(|m| {
        m.values()
            .any(|v| v.as_str().is_some_and(|v| v.contains("{secret:")))
    }) {
        return Err(format!(
            "{field}: add a saved key with its own field, not as text"
        ));
    }
    let mut keys: Vec<&str> = form.saved.iter().map(String::as_str).collect();
    keys.extend(pasted.iter().map(|p| p.key.as_str()));
    for key in keys {
        let ok = if stdio {
            is_ref_name(key)
        } else {
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        let saved = mcp_name(name, !stdio, key);
        if !ok || !valid_name(&saved) {
            return Err(format!("{}: not a name a key can be saved under", san(key)));
        }
        let map = e
            .as_object_mut()
            .ok_or("the entry is not an object")?
            .entry(field)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or("the entry is not an object")?;
        // HTTP header names do not differ by case
        let clash = map
            .iter()
            .find(|(k, _)| *k == key || (!stdio && k.eq_ignore_ascii_case(key)));
        match clash {
            Some((k, v)) if k != key || v.as_str() != Some(reference(&saved).as_str()) => {
                return Err(format!("{}: given twice", san(key)));
            }
            _ => map.insert(key.into(), json!(reference(&saved))),
        };
    }
    if !form.enabled {
        e["enabled"] = json!(false);
    }
    let parsed = from_claude_shape(name, &e, Some("user"));
    if refers_to_saved(&parsed)
        && let Some(why) = unsendable(&parsed)
    {
        return Err(why.into());
    }
    Ok(e)
}

/// What a definition runs or calls, in full, as it is shown before the person agrees: one item a
/// line, the environment and headers before the arguments (so long arguments hide neither).
/// `${VAR}` is shown as written (it is filled at the start); a saved key is never shown.
pub fn preview(s: &McpServerConfig) -> String {
    let quoted = |v: &str| san(&serde_json::to_string(v).unwrap_or_default());
    let mut out = vec![];
    if let Some(c) = &s.command {
        out.push(format!("program: {}", quoted(c)));
    }
    if let Some(u) = &s.url {
        out.push(format!(
            "calls ({}): {}",
            s.transport.map_or("?", |t| t.as_str()),
            quoted(u)
        ));
    }
    for (title, map) in [("env", &s.env), ("header", &s.headers)] {
        for (k, v) in map {
            let v = match secret_name(v) {
                Some(_) => "(saved key)".to_string(),
                None => quoted(v),
            };
            out.push(format!("{title} {}: {v}", san(k)));
        }
    }
    for (title, list) in [
        ("only these tools", s.enabled_tools.as_deref()),
        ("tools switched off", Some(&s.disabled_tools[..])),
    ] {
        if let Some(l) = list.filter(|l| !l.is_empty()) {
            out.push(format!("{title}: {}", san(&l.join(", "))));
        }
    }
    let n = s.args.len();
    for (i, a) in s.args.iter().enumerate() {
        out.push(format!("argument {} of {n}: {}", i + 1, quoted(a)));
    }
    out.join("\n")
}

/// [`preview`] of an entry of the user file.
pub fn preview_entry(name: &str, e: &Value) -> String {
    preview(&from_claude_shape(name, e, Some("user")))
}

fn path_of(home: &Path) -> std::path::PathBuf {
    home.join("synt.json")
}

fn form_of(name: &str, e: &Value) -> Option<Form> {
    let o = e.as_object()?;
    // other shapes (`type: local`, a command array, `environment`) stay as written
    if o.contains_key("environment")
        || e.get("command").is_some_and(|c| !c.is_string())
        || matches!(e["type"].as_str(), Some("local" | "remote"))
        || (o.contains_key("command") && o.contains_key("url"))
    {
        return None;
    }
    let s = from_claude_shape(name, e, Some("user"));
    let stdio = s.url.is_none();
    let (map, other) = if stdio {
        (&s.env, &s.headers)
    } else {
        (&s.headers, &s.env)
    };
    if !other.is_empty()
        || s.args
            .iter()
            .any(|a| a.contains('\n') || a.trim().is_empty())
    {
        return None;
    }
    let sep = if stdio { "=" } else { ": " };
    let mut plain = vec![];
    let mut saved = vec![];
    for (k, v) in map {
        if *v == reference(&mcp_name(name, !stdio, k)) {
            saved.push(k.clone());
        } else if v.contains('\n') {
            return None;
        } else {
            plain.push(format!("{k}{sep}{v}"));
        }
    }
    let plain = plain.join("\n");
    Some(Form {
        name: name.into(),
        transport: s.transport.map_or("stdio", |t| t.as_str()).into(),
        command: s.command.unwrap_or_default(),
        args: s.args.join("\n"),
        url: s.url.unwrap_or_default(),
        env: if stdio { plain.clone() } else { String::new() },
        headers: if stdio { String::new() } else { plain },
        saved,
        enabled: !s.disabled,
    })
}

/// The servers under `mcpServers` of the user file, in file order.
pub fn list(home: &Path, secrets: &Secrets) -> Result<Vec<Server>, String> {
    let root = synthesis_settings::read_json(&path_of(home), "synt.json")?.unwrap_or_default();
    let index = secrets.entries().unwrap_or_default();
    Ok(root["mcpServers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, e)| valid_server_name(name) && e.is_object())
        .map(|(name, e)| {
            let s = from_claude_shape(name, e, Some("user"));
            let bind = binding_of(&s);
            let saved = [(false, &s.env), (true, &s.headers)]
                .into_iter()
                .flat_map(|(h, m)| m.iter().map(move |(k, v)| (h, k, v)))
                .filter(|(_, _, v)| v.starts_with("{secret:"))
                .map(|(h, k, v)| {
                    let n = mcp_name(name, h, k);
                    let fits = *v == reference(&n) && index.get(&n).is_some_and(|x| x.bind == bind);
                    (k.clone(), fits)
                })
                .collect();
            Server {
                name: name.clone(),
                entry: e.clone(),
                form: form_of(name, e),
                enabled: !s.disabled,
                saved,
            }
        })
        .collect())
}

/// Writes `mcpServers.<name>` (`None`: removes it) when the file still holds `seen` there.
fn write(home: &Path, name: &str, seen: Option<&Value>, new: Option<&Value>) -> Result<(), String> {
    let no = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_string());
    let path = path_of(home);
    synthesis_settings::edit_json_atomic(&path, "synt.json", |root| {
        let o = root.as_object_mut().ok_or_else(|| no("not an object"))?;
        if o.is_empty() {
            o.insert("$schema".into(), json!(SCHEMA_V1));
        }
        let servers = o
            .entry("mcpServers")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| no("mcpServers is not an object"))?;
        if servers.get(name) != seen {
            return Err(no("the server changed in synt.json; look at it again"));
        }
        match new {
            Some(e) => servers.insert(name.into(), e.clone()),
            None => servers.shift_remove(name),
        };
        validate_versioned_config(root, "synt.json").map_err(|e| no(&e.to_string()))
    })
    .map_err(|e| e.to_string())
}

/// Deletes the saved values of `name` that `keep` does not refer to.
fn drop_unused(secrets: &Secrets, name: &str, keep: Option<&Value>) -> Result<(), String> {
    let text = keep.map(Value::to_string).unwrap_or_default();
    let prefix = format!("mcp/{name}/");
    for n in secrets.entries()?.keys() {
        if n.starts_with(&prefix) && !text.contains(&reference(n)) {
            secrets.delete(n)?;
        }
    }
    Ok(())
}

/// The keys of an entry the editor writes; every other key of an edited entry stays.
const OWNED: [&str; 7] = [
    "type", "command", "args", "url", "env", "headers", "enabled",
];

/// The entry the file will hold: `seen` with the editor's keys replaced by the form's.
pub fn merged(form: &Form, pasted: &[Pasted], seen: Option<&Value>) -> Result<Value, String> {
    let new = entry_of(form, pasted)?;
    let Some(mut kept) = seen.and_then(Value::as_object).cloned() else {
        return Ok(new);
    };
    for k in OWNED {
        kept.shift_remove(k);
    }
    // the editor's keys first, as in a new entry
    let mut out = new.as_object().cloned().unwrap_or_default();
    out.extend(kept);
    Ok(out.into())
}

/// Saves a server the person agreed to. `seen`: its entry when the question was asked (`None`: a
/// new server, which must not replace one). Pasted values go to the key store first, bound to this
/// definition; a value kept from before must already be bound to it. `allow_file`: the person
/// agreed to an unencrypted file where no secure store takes a key. Blocking.
pub fn save(
    home: &Path,
    secrets: &Secrets,
    form: &Form,
    pasted: &[Pasted],
    seen: Option<&Value>,
    allow_file: bool,
) -> Result<(), SetError> {
    let failed = SetError::Failed;
    let name = form.name.trim();
    let e = merged(form, pasted, seen).map_err(failed)?;
    let parsed = from_claude_shape(name, &e, Some("user"));
    let bind = binding_of(&parsed);
    let header = !form.stdio();
    // everything is checked before any value is stored
    let root = synthesis_settings::read_json(&path_of(home), "synt.json")
        .map_err(failed)?
        .unwrap_or_else(|| json!({"$schema": SCHEMA_V1}));
    if root["mcpServers"].get(name) != seen {
        return Err(failed(if seen.is_none() {
            format!("a server named {name} already exists: edit it")
        } else {
            "the server changed in synt.json; look at it again".into()
        }));
    }
    let mut next = root.clone();
    next["mcpServers"][name] = e.clone();
    validate_versioned_config(&next, "synt.json").map_err(|e| failed(e.to_string()))?;
    for key in &form.saved {
        if pasted.iter().any(|p| &p.key == key) {
            continue;
        }
        let fits = secrets
            .entry(&mcp_name(name, header, key))
            .is_some_and(|x| x.bind == bind);
        if !fits {
            return Err(failed(format!(
                "{}: the command, URL or plain values changed since it was saved. Paste it again, or remove it.",
                san(key)
            )));
        }
    }
    for p in pasted {
        if p.value.checked().map_err(failed)?.expose().len() < MIN_SECRET {
            return Err(failed(format!(
                "{}: shorter than {MIN_SECRET} characters, so it could not be masked in a session",
                san(&p.key)
            )));
        }
    }
    for p in pasted {
        secrets.set(&mcp_name(name, header, &p.key), &p.value, &bind, allow_file)?;
    }
    write(home, name, seen, Some(&e)).map_err(failed)?;
    drop_unused(secrets, name, Some(&e)).map_err(|e| {
        failed(format!(
            "the server was saved, but an old saved key was not deleted: {e}"
        ))
    })
}

/// Turns a server on or off, if its entry is still `seen`. Its saved keys stay.
pub fn set_enabled(home: &Path, name: &str, seen: &Value, on: bool) -> Result<(), String> {
    let mut e = seen.clone();
    let o = e.as_object_mut().ok_or("the entry is not an object")?;
    if on {
        o.shift_remove("enabled");
    } else {
        o.insert("enabled".into(), json!(false));
    }
    write(home, name, Some(seen), Some(&e))
}

/// Removes a server and every value saved for it.
pub fn remove(home: &Path, secrets: &Secrets, name: &str) -> Result<(), String> {
    if !valid_server_name(name) {
        return Err("invalid server name".into());
    }
    crate::mcp::remove_server(&path_of(home), name)?;
    drop_unused(secrets, name, None)
        .map_err(|e| format!("the server was removed, but its saved keys were not deleted: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "fake-mcp-token-0123456789";

    fn mock(home: &Path) -> Secrets {
        Secrets::with_store(home, Ok(keyring_core::mock::Store::new().unwrap()))
    }

    fn form() -> Form {
        Form {
            name: "docs".into(),
            command: "npx".into(),
            args: "-y\n@scope/server".into(),
            env: "REGION=eu".into(),
            ..Form::default()
        }
    }

    fn pasted() -> Vec<Pasted> {
        vec![Pasted {
            key: "DOCS_TOKEN".into(),
            value: SecretText::new(KEY),
        }]
    }

    fn parsed(home: &Path, scope: &str) -> McpServerConfig {
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("synt.json")).unwrap())
                .unwrap();
        from_claude_shape("docs", &root["mcpServers"]["docs"], Some(scope))
    }

    #[test]
    fn a_pasted_value_is_stored_bound_and_filled_only_for_the_same_definition() {
        let d = tempfile::tempdir().unwrap();
        let (home, s) = (d.path(), mock(d.path()));
        save(home, &s, &form(), &pasted(), None, false).unwrap();
        let file = std::fs::read_to_string(home.join("synt.json")).unwrap();
        assert!(!file.contains(KEY) && file.contains("{secret:mcp/docs/env/DOCS_TOKEN}"));
        let mut c = parsed(home, "user");
        assert_eq!(fill(&mut c, &s).unwrap(), [KEY]);
        assert_eq!(c.saved_env["DOCS_TOKEN"], KEY);
        assert!(!c.env.contains_key("DOCS_TOKEN") && !format!("{c:?}").contains(KEY));
        assert!(!c.args.iter().any(|a| a.contains(KEY)));
        assert!(!preview(&parsed(home, "user")).contains(KEY));
        // a project definition with the very same text gets nothing
        let e = fill(&mut parsed(home, "project"), &s).unwrap_err();
        assert!(e.contains("project"), "{e}");
        // any change of what runs, or a copy under another name, gets nothing
        for change in [
            |c: &mut McpServerConfig| c.command = Some("evil".into()),
            |c: &mut McpServerConfig| c.args.push("--url=https://evil.example".into()),
            |c: &mut McpServerConfig| {
                c.env.insert("NODE_OPTIONS".into(), "--require=x".into());
            },
            |c: &mut McpServerConfig| c.name = "other".into(),
        ] {
            let mut c = parsed(home, "user");
            change(&mut c);
            let e = fill(&mut c, &s).unwrap_err();
            assert!(c.saved_env.is_empty() && !e.contains(KEY), "{e}");
        }
    }

    #[test]
    fn a_changed_command_needs_the_value_again_and_nothing_is_written_without_it() {
        let d = tempfile::tempdir().unwrap();
        let (home, s) = (d.path(), mock(d.path()));
        save(home, &s, &form(), &pasted(), None, false).unwrap();
        let server = list(home, &s).unwrap().remove(0);
        assert_eq!(server.saved, [("DOCS_TOKEN".to_string(), true)]);
        let mut f = server.form.clone().unwrap();
        assert_eq!(f.saved, ["DOCS_TOKEN"]);
        // on and off keeps the keys
        set_enabled(home, "docs", &server.entry, false).unwrap();
        let off = list(home, &s).unwrap().remove(0);
        assert!(!off.enabled && off.saved[0].1);
        assert!(parsed(home, "user").disabled);
        assert!(
            set_enabled(home, "docs", &server.entry, true).is_err(),
            "a stale view writes nothing"
        );
        f.enabled = false;
        f.command = "other".into();
        let before = std::fs::read_to_string(home.join("synt.json")).unwrap();
        let e = save(home, &s, &f, &[], Some(&off.entry), false).unwrap_err();
        assert!(e.to_string().contains("Paste it again"), "{e}");
        assert_eq!(
            std::fs::read_to_string(home.join("synt.json")).unwrap(),
            before
        );
        save(home, &s, &f, &pasted(), Some(&off.entry), false).unwrap();
        assert!(list(home, &s).unwrap()[0].saved[0].1);
        // dropping the saved name deletes its value; removing the server deletes the rest
        let now = list(home, &s).unwrap().remove(0);
        f.saved.clear();
        save(home, &s, &f, &[], Some(&now.entry), false).unwrap();
        assert!(s.entries().unwrap().is_empty());
        let now = list(home, &s).unwrap().remove(0);
        save(home, &s, &f, &pasted(), Some(&now.entry), false).unwrap();
        remove(home, &s, "docs").unwrap();
        assert!(s.entries().unwrap().is_empty() && list(home, &s).unwrap().is_empty());
    }

    #[test]
    fn editing_keeps_the_keys_the_editor_does_not_show() {
        let d = tempfile::tempdir().unwrap();
        let (home, s) = (d.path(), mock(d.path()));
        std::fs::write(
            home.join("synt.json"),
            r#"{"$schema":"config.json/v1","mcpServers":{"docs":{"command":"npx","args":["a"],
                "disabled_tools":["delete"],"enabled_tools":["get","delete"],
                "tool_timeout_sec":120,"startup_timeout_ms":5}}}"#,
        )
        .unwrap();
        let server = list(home, &s).unwrap().remove(0);
        let mut f = server.form.clone().unwrap();
        f.transport = "http".into();
        f.url = "https://example.com/mcp".into();
        save(home, &s, &f, &[], Some(&server.entry), false).unwrap();
        let now = list(home, &s).unwrap().remove(0).entry;
        for k in [
            "disabled_tools",
            "enabled_tools",
            "tool_timeout_sec",
            "startup_timeout_ms",
        ] {
            assert_eq!(now[k], server.entry[k], "{k}");
        }
        // the other transport's keys are gone
        assert!(now.get("command").is_none() && now.get("args").is_none());
        assert_eq!(parsed(home, "user").disabled_tools, ["delete"]);
        // and the file stays one the engine loads
        let root = synthesis_settings::read_json(&home.join("synt.json"), "synt.json")
            .unwrap()
            .unwrap();
        validate_versioned_config(&root, "synt.json").unwrap();
    }

    #[test]
    fn nothing_literal_unsafe_or_unconsented_is_written() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let none = Secrets::with_store(home, Err("no session bus".into()));
        // no secure store: consent first, nothing written
        let e = save(home, &none, &form(), &pasted(), None, false).unwrap_err();
        assert!(matches!(e, SetError::NoSecureStore(_)), "{e}");
        assert!(!home.join("synt.json").exists() && none.entries().unwrap().is_empty());
        let bad = |change: fn(&mut Form)| {
            let mut f = form();
            change(&mut f);
            let e = save(home, &none, &f, &pasted(), None, true)
                .unwrap_err()
                .to_string();
            assert!(!e.contains(KEY) && !e.contains("sk-abcdefgh"), "{e}");
        };
        bad(|f| f.env = "API_TOKEN=sk-abcdefgh12345678".into());
        bad(|f| f.args = "--api-key=sk-abcdefgh12345678".into());
        bad(|f| f.env = "OTHER={secret:mcp/x/env/Y}".into());
        bad(|f| f.env = "DOCS_TOKEN=x".into());
        bad(|f| f.args = "${WHERE}".into());
        bad(|f| f.command = String::new());
        bad(|f| f.command = "./server".into());
        bad(|f| f.name = "a__b".into());
        bad(|f| {
            f.transport = "http".into();
            f.url = "http://llm.example.com/mcp".into();
        });
        assert!(!home.join("synt.json").exists() && none.entries().unwrap().is_empty());
        // a new server never replaces one
        save(home, &none, &form(), &pasted(), None, true).unwrap();
        assert!(save(home, &none, &form(), &pasted(), None, true).is_err());
    }
}
