//! Settings that are not one value: hooks, verification checks and the notify command
//! (docs/specs/settings-ui.md 4.6, 4.7). Each change is made to what the USER file holds at the
//! moment of writing, names the entry it replaces as it was read (a changed entry is not written
//! over), keeps the keys it does not know, and comes with the exact text the person agrees to.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use synthesis_browser::secret::{SecretSpec, Source, parse_secrets};
use synthesis_config::secrets::{Binding, browser_name, reference};
use synthesis_harness::sanitize_for_display;
use synthesis_mcp::Workspace;

use crate::store::{SetError, SettingsStore, apply, has_secret_literal, invalid};

/// The events a hook can run on (`synthesis_hooks::HookEvent`).
pub const HOOK_EVENTS: [&str; 9] = [
    "PreToolUse",
    "PostToolUse",
    "UserPromptSubmit",
    "Stop",
    "SubagentStop",
    "SessionStart",
    "SessionEnd",
    "Notification",
    "PreCompact",
];

/// A hook of the user file as it was read: the event, its group and the entry in it.
#[derive(Clone, Debug, PartialEq)]
pub struct HookAt {
    pub event: String,
    pub group: Value,
    pub hook: Value,
}

/// The hook editor's fields, as typed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HookForm {
    pub event: String,
    pub matcher: String,
    pub command: String,
    /// The `if` filter (`Bash(git *)`).
    pub condition: String,
    /// Seconds; empty: the event's default.
    pub timeout: String,
    pub fail_open: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckForm {
    pub id: String,
    pub text: String,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotifyForm {
    /// `command` or `desktop`.
    pub kind: String,
    /// One argument per line, the program first.
    pub command: String,
    /// Seconds; empty: the default (10).
    pub timeout: String,
    pub network: bool,
    pub include_text: bool,
}

/// A browser login as typed. The value itself is never here: a pasted one goes to the key
/// store, and the file holds a reference.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoginForm {
    pub name: String,
    /// One origin per line.
    pub origins: String,
    /// `password`, `username`, `totp` or empty (any field).
    pub field: String,
    /// `{env:SYNT_...}` or `{file:/...}`; empty: the pasted value, or what the file holds.
    pub reference: String,
}

/// A use of a login that needs no question (for runs nobody can answer).
#[derive(Clone, Debug, PartialEq)]
pub enum Approval {
    /// Browsing with a saved profile.
    Profile(String),
    /// Typing a login's value into one of its origins.
    Secret { secret: String, origin: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Compound {
    /// Adds (`old: None`), replaces or removes (`new: None`) one hook.
    Hook {
        old: Option<HookAt>,
        new: Option<HookForm>,
    },
    /// Adds, replaces or removes one required check.
    Check {
        old: Option<Value>,
        new: Option<CheckForm>,
    },
    /// Writes the notification settings, or removes them (`None`).
    Notify(Option<NotifyForm>),
    /// Adds, replaces or removes one `synt.browser.secrets` entry. `pasted`: its value was just
    /// pasted and is saved in the key store before this is written.
    Login {
        old: Option<(String, Value)>,
        new: Option<LoginForm>,
        pasted: bool,
    },
    /// Sets the extra domains of one browser profile (one per line), or removes its entry.
    Profile {
        name: String,
        old: Option<Value>,
        domains: Option<String>,
    },
    /// Adds or removes one pre-approval.
    Approve { what: Approval, add: bool },
    /// Sets or removes one variable of `env`.
    Env {
        name: String,
        old: Option<Value>,
        new: Option<String>,
    },
}

/// A variable the loader takes and that points hooks at no project code.
fn env_ok(name: &str, value: &str, guard: &Guard) -> Result<(), String> {
    let mut c = name.chars();
    if name.len() > 200
        || !c
            .next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        || !c.all(|x| x.is_ascii_alphanumeric() || x == '_')
    {
        return Err("name: letters, digits and _, not starting with a digit".into());
    }
    if synthesis_settings::is_secret_env_key(name) {
        return Err(format!(
            "{name}: a secret-shaped name is refused (settings never hold credentials)"
        ));
    }
    plain("value", value, 4096)?;
    let upper = name.to_ascii_uppercase();
    let loader = upper.starts_with("LD_") || upper.starts_with("DYLD_");
    if upper == "PATH" || loader || CODE_VARS.contains(&upper.as_str()) {
        // an empty or relative element is the folder the command runs in; the loader also takes
        // blanks and `;` between its elements
        let parts: Vec<&str> = if loader {
            value.split([' ', ';']).collect()
        } else {
            vec![value]
        };
        if parts
            .iter()
            .flat_map(std::env::split_paths)
            .any(|p| !p.is_absolute() || guard.names(&p.to_string_lossy(), true))
        {
            return Err(format!(
                "value: every element of {name} is an absolute path outside the workspace"
            ));
        }
        return Ok(());
    }
    // `NODE_OPTIONS=--require=/w/x.js`, path lists
    for word in value.split([' ', '=']) {
        let word = word.trim_matches(['"', '\'']);
        if is_url(word) {
            continue;
        }
        let list: Vec<PathBuf> = std::env::split_paths(word).collect();
        for p in &list {
            let p = p.to_string_lossy();
            if (list.len() > 1 && p.is_empty()) || p == "." || p == ".." || guard.names(&p, true) {
                return Err(format!(
                    "value: {name} names the current folder, a relative path or the workspace; hooks run outside the sandbox"
                ));
            }
        }
    }
    Ok(())
}

/// Variables whose value names code a program loads.
const CODE_VARS: [&str; 9] = [
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "NODE_PATH",
    "PERL5LIB",
    "RUBYLIB",
    "GIT_CONFIG_GLOBAL",
];

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty())
}

/// `entry` as the engine reads it, or why it would be skipped.
fn login_spec(name: &str, entry: &Value) -> Result<SecretSpec, String> {
    let mut one = Map::new();
    one.insert(name.into(), entry.clone());
    let (mut ok, diag) = parse_secrets(&one);
    ok.remove(name).ok_or_else(|| {
        diag.first()
            .map(|d| d.trim_end_matches(", skipped").to_string())
            .unwrap_or_else(|| "the entry is not valid".into())
    })
}

/// The checked entry of a login form: `base` (what it replaces) with the form's keys over it.
fn login_entry(
    f: &LoginForm,
    base: Option<&Value>,
    pasted: bool,
    guard: &Guard,
) -> Result<(Value, SecretSpec), String> {
    let name = f.name.as_str();
    let reference_typed = f.reference.trim();
    let old_source = base.and_then(|b| b["source"].as_str());
    let source = match (pasted, reference_typed) {
        (true, "") => reference(&browser_name(name)),
        (true, _) => return Err("give a pasted value or a reference, not both".into()),
        (false, "") => old_source
            .ok_or("paste the value, or give an {env:...} or {file:...} reference")?
            .to_string(),
        (false, r) if r.starts_with("{secret:") && Some(r) != old_source => {
            return Err("reference: use {env:SYNT_...} or {file:/...}, or paste the value".into());
        }
        (false, r) => r.to_string(),
    };
    plain("reference", &source, 4096)?;
    let mut origins = vec![];
    for o in lines(&f.origins) {
        plain("origins", o, 512)?;
        origins.push(o);
    }
    let mut e = base.and_then(Value::as_object).cloned().unwrap_or_default();
    e.insert("source".into(), json!(source));
    e.insert("origins".into(), json!(origins));
    match f.field.as_str() {
        "" => e.shift_remove("field_kind"),
        k => e.insert("field_kind".into(), json!(k)),
    };
    let mut e = Value::Object(e);
    let spec = login_spec(name, &e)?;
    // what is written is what the engine compares: the normalised origins
    e["origins"] = json!(spec.origins);
    match &spec.source {
        Source::File(p) if guard.names(&p.to_string_lossy(), false) => {
            return Err(
                "reference: the file is inside the workspace; a project would decide the value"
                    .into(),
            );
        }
        Source::Saved(_) if !pasted => {
            let before = base.and_then(|b| login_spec(name, b).ok());
            if before.is_none_or(|b| b.binding(name) != spec.binding(name)) {
                return Err(
                    "a saved value is only typed where it was saved for. Paste the value again"
                        .into(),
                );
            }
        }
        _ => {}
    }
    Ok((e, spec))
}

fn login_lines(name: &str, entry: &Value, pasted: bool) -> String {
    let shown = |v: &Value| sanitize_for_display(v.as_str().unwrap_or("?"));
    let mut out = vec![format!("login: {}", sanitize_for_display(name))];
    for o in entry["origins"].as_array().into_iter().flatten() {
        out.push(format!("may be typed into: {}", shown(o)));
    }
    out.push(match entry["field_kind"].as_str() {
        Some(k) => format!("only into a {} field", sanitize_for_display(k)),
        None => "into any text field".into(),
    });
    let source = shown(&entry["source"]);
    out.push(if source.starts_with("{secret:") {
        if pasted {
            "value: the one pasted now, saved on this computer".into()
        } else {
            "value: the one saved on this computer".into()
        }
    } else {
        format!("value read from: {source}")
    });
    out.join("\n")
}

/// Keeps the pre-approved (login, origin) pairs `keep` accepts.
fn retain_approvals(doc: &mut Value, keep: impl Fn(&Value) -> bool) {
    if let Some(a) = doc
        .pointer_mut("/synt/browser/approved/secrets")
        .and_then(Value::as_array_mut)
    {
        a.retain(|x| keep(x));
    }
}

/// `synt.browser.<table>.<name>`, only if it still holds `old`.
fn change_entry(
    doc: &mut Value,
    table: &str,
    name: &str,
    old: Option<&Value>,
    new: Option<&Value>,
) -> Result<(), String> {
    let now = doc
        .get("synt")
        .and_then(|s| s.get("browser"))
        .and_then(|b| b.get(table))
        .and_then(|t| t.get(name));
    if now != old {
        return Err(match old {
            Some(_) => GONE.into(),
            None => format!("{name}: there is already an entry of this name; edit it"),
        });
    }
    apply(doc, &["synt", "browser", table, name], new.cloned()).map_err(|e| e.to_string())
}

fn change_approval(doc: &mut Value, what: &Value, list: &str, add: bool) -> Result<(), String> {
    let path = ["synt", "browser", "approved", list];
    let mut all = match path.iter().try_fold(&*doc, |d, s| d.get(s)) {
        None => vec![],
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err("synt.browser.approved: it is not a list in the file".into()),
    };
    // an entry of the file may carry keys of its own
    let same = |x: &Value| match what.as_object() {
        Some(o) => o.iter().all(|(k, v)| x.get(k) == Some(v)),
        None => x == what,
    };
    if add {
        if !all.iter().any(same) {
            all.push(what.clone());
        }
    } else {
        all.retain(|x| !same(x));
    }
    apply(doc, &path, Some(Value::Array(all))).map_err(|e| e.to_string())
}

impl Compound {
    /// The store name and binding a pasted login value must be saved under.
    pub fn saved_binding(&self) -> Option<(String, Binding)> {
        let Compound::Login {
            new: Some(f),
            pasted: true,
            ..
        } = self
        else {
            return None;
        };
        let name = browser_name(&f.name);
        let e = json!({"source": reference(&name), "origins": lines(&f.origins).collect::<Vec<_>>(),
            "field_kind": Some(f.field.as_str()).filter(|k| !k.is_empty())});
        let spec = login_spec(&f.name, &e).ok()?;
        Some((name, spec.binding(&f.name)))
    }
}

/// What the person is asked before a [`Compound`] is written.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub key: &'static str,
    pub label: &'static str,
    pub reason: String,
    /// Exactly what is written or removed, one item per line.
    pub detail: String,
    /// `false`: the change only narrows and is written without a question.
    pub confirm: bool,
}

/// A line the person can read as it is: nothing invisible, reordering or multi-line.
fn plain(what: &str, s: &str, max: usize) -> Result<(), String> {
    if s.len() > max {
        return Err(format!("{what}: longer than {max} bytes"));
    }
    if s.chars().any(char::is_control) || sanitize_for_display(s) != s {
        return Err(format!(
            "{what}: it has line breaks, invisible or control characters"
        ));
    }
    if s.split_whitespace()
        .any(|w| has_secret_literal(&json!(w.trim_matches(['"', '\'']))))
    {
        return Err(format!(
            "{what}: looks like a credential; settings never hold credentials"
        ));
    }
    Ok(())
}

/// The folders whose files a repository controls, for the "no program from the workspace" rules.
pub(crate) struct Guard {
    ws: Workspace,
    cwd: PathBuf,
    user_home: PathBuf,
}

impl Guard {
    pub(crate) fn new(cwd: &Path, user_home: &Path, extra: &[PathBuf]) -> Self {
        let mut roots = vec![
            cwd.to_path_buf(),
            synthesis_settings::find_project_root(cwd),
        ];
        roots.extend(extra.iter().cloned());
        Guard {
            ws: Workspace::new(&roots),
            cwd: cwd.to_path_buf(),
            user_home: user_home.to_path_buf(),
        }
    }

    fn expanded(&self, w: &str) -> PathBuf {
        for p in ["~/", "$HOME/", "${HOME}/"] {
            if let Some(rest) = w.strip_prefix(p) {
                return self.user_home.join(rest);
            }
        }
        PathBuf::from(w)
    }

    /// Whether the word `w` names something a repository controls. `program`: it is the program
    /// of a command, so a bare name is looked up on `PATH`, not in the folder. Any relative word
    /// with a separator counts: it is looked up in whatever folder the command runs in.
    pub(crate) fn names(&self, w: &str, program: bool) -> bool {
        if w.is_empty() || (is_url(w) && !self.cwd.join(w).exists()) {
            return false;
        }
        if w == "." || w == ".." {
            return !program;
        }
        let p = self.expanded(w);
        if p.is_absolute() {
            return self.ws.holds(&p);
        }
        w.contains('/')
            || (cfg!(windows) && w.contains('\\'))
            || (!program && self.cwd.join(&p).is_file())
    }

    /// The word of a shell command that points into the workspace.
    // shortcut: a text check of a shell line, not an interpreter: `npm run`, `make`, variables and
    // substitutions can still reach project code (the question says so); parse the line if needed
    pub(crate) fn shell(&self, command: &str) -> Option<String> {
        for v in ["PROJECT_DIR", "$PWD", "${PWD}", "$(pwd)", "`pwd`"] {
            if command.contains(v) {
                return Some(v.into());
            }
        }
        command
            .split([';', '|', '&', '(', ')', '\n'])
            .find_map(|segment| {
                segment
                    .split([' ', '\t', '<', '>', '='])
                    .map(|w| w.trim_matches(['"', '\'', '`']))
                    .filter(|w| !w.is_empty())
                    .enumerate()
                    .find(|(i, w)| self.names(w, *i == 0))
                    .map(|(_, w)| w.to_string())
            })
    }

    /// An absolute program file outside the workspace, for the settings that start one.
    pub(crate) fn program(&self, path: &str) -> Result<(), String> {
        plain("the program", path, 4096)?;
        let p = Path::new(path);
        if !p.is_absolute() || !p.is_file() {
            return Err("not an existing program file given by its absolute path".into());
        }
        if self.ws.holds(p) {
            return Err("it is inside the workspace: a project would decide what runs".into());
        }
        Ok(())
    }
}

/// `scheme://...`
fn is_url(w: &str) -> bool {
    w.split_once("://").is_some_and(|(s, _)| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    })
}

fn hook_command(h: &Value) -> &str {
    h["command"].as_str().unwrap_or_default()
}

/// One hook as the person reads it.
fn hook_lines(event: &str, matcher: Option<&str>, h: &Value) -> String {
    let shown = |s: &str| sanitize_for_display(s);
    let mut out = vec![format!("event: {}", shown(event))];
    out.push(match matcher.filter(|m| !m.is_empty()) {
        Some(m) => format!("matcher: {}", shown(m)),
        None => "matcher: (every call)".into(),
    });
    if let Some(c) = h["if"].as_str() {
        out.push(format!("only if: {}", shown(c)));
    }
    out.push("command:".into());
    out.extend(hook_command(h).lines().map(&shown));
    out.push(match h["timeout"].as_u64().filter(|t| *t > 0) {
        Some(t) => format!("timeout: {t} s"),
        None => "timeout: the event's default".into(),
    });
    if matches!(event, "PreToolUse" | "UserPromptSubmit") {
        out.push(if h["fail_open"] == json!(true) {
            "if the hook fails: the call goes on (fail open)".into()
        } else {
            "if the hook fails: the call is blocked".into()
        });
    }
    out.join("\n")
}

/// The checked hook entry: `base` (the entry it replaces) with the form's keys written over it.
fn hook_entry(f: &HookForm, base: Option<&Value>, guard: &Guard) -> Result<Value, String> {
    if !HOOK_EVENTS.contains(&f.event.as_str()) {
        return Err("event: choose one of the events".into());
    }
    let command = f.command.trim();
    if command.is_empty() {
        return Err("command: it is empty".into());
    }
    plain("command", command, 4096)?;
    plain("matcher", f.matcher.trim(), 512)?;
    plain("only if", f.condition.trim(), 512)?;
    if synthesis_hooks::matcher_invalid(Some(f.matcher.trim()).filter(|m| !m.is_empty())) {
        return Err("matcher: not a valid regular expression".into());
    }
    if let Some(w) = guard.shell(command) {
        return Err(format!(
            "command: `{w}` is a relative path or points into the workspace; a hook runs outside the sandbox, so it never runs project files. Use absolute paths outside the workspace"
        ));
    }
    let mut h = base.and_then(Value::as_object).cloned().unwrap_or_default();
    h.insert("type".into(), json!("command"));
    h.insert("command".into(), json!(command));
    match f.timeout.trim() {
        "" => {
            h.shift_remove("timeout");
        }
        t => {
            let t: u64 = t
                .parse()
                .ok()
                .filter(|t| (1..=86_400).contains(t))
                .ok_or("timeout: whole seconds from 1 to 86400")?;
            h.insert("timeout".into(), json!(t));
        }
    }
    match f.condition.trim() {
        "" => h.shift_remove("if"),
        c => h.insert("if".into(), json!(c)),
    };
    if f.fail_open {
        h.insert("fail_open".into(), json!(true));
    } else {
        h.shift_remove("fail_open");
    }
    Ok(Value::Object(h))
}

const GONE: &str = "it changed in the file since it was shown; nothing was written";

fn change_hooks(
    doc: &mut Value,
    old: Option<&HookAt>,
    new: Option<&(String, String, Value)>,
) -> Result<(), String> {
    let mut all = match doc.get("hooks") {
        None => Map::new(),
        Some(Value::Object(o)) => o.clone(),
        Some(_) => return Err("hooks: it is not an object in the file".into()),
    };
    // where the old entry is: (event, group index, entry index)
    let at = match old {
        None => None,
        Some(o) => {
            let groups = all.get(&o.event).and_then(Value::as_array).ok_or(GONE)?;
            let g = groups.iter().position(|g| *g == o.group).ok_or(GONE)?;
            let h = groups[g]["hooks"]
                .as_array()
                .and_then(|a| a.iter().position(|h| *h == o.hook))
                .ok_or(GONE)?;
            Some((o.event.clone(), g, h))
        }
    };
    let list = |all: &mut Map<String, Value>, event: &str| -> Result<Vec<Value>, String> {
        match all.get(event) {
            None => Ok(vec![]),
            Some(Value::Array(a)) => Ok(a.clone()),
            Some(_) => Err(format!("hooks.{event}: it is not a list in the file")),
        }
    };
    // an edit that stays in its group is made in place
    if let (Some((event, g, h)), Some((to, matcher, entry))) = (&at, new) {
        let mut groups = list(&mut all, event)?;
        let alone = groups[*g]["hooks"].as_array().is_some_and(|a| a.len() == 1);
        let same = groups[*g]["matcher"].as_str().unwrap_or_default() == matcher;
        if event == to && (same || alone) {
            let group = groups[*g].as_object_mut().ok_or(GONE)?;
            if matcher.is_empty() {
                group.shift_remove("matcher");
            } else {
                group.insert("matcher".into(), json!(matcher));
            }
            group["hooks"][*h] = entry.clone();
            all.insert(event.clone(), Value::Array(groups));
            doc_hooks(doc, all);
            return Ok(());
        }
    }
    if let Some((event, g, h)) = &at {
        let mut groups = list(&mut all, event)?;
        let hooks = groups[*g]["hooks"].as_array_mut().ok_or(GONE)?;
        hooks.remove(*h);
        if hooks.is_empty() {
            groups.remove(*g);
        }
        if groups.is_empty() {
            all.shift_remove(event);
        } else {
            all.insert(event.clone(), Value::Array(groups));
        }
    }
    if let Some((event, matcher, entry)) = new {
        let mut groups = list(&mut all, event)?;
        let mut group = Map::new();
        if !matcher.is_empty() {
            group.insert("matcher".into(), json!(matcher));
        }
        group.insert("hooks".into(), json!([entry]));
        groups.push(Value::Object(group));
        all.insert(event.clone(), Value::Array(groups));
    }
    doc_hooks(doc, all);
    Ok(())
}

fn doc_hooks(doc: &mut Value, all: Map<String, Value>) {
    if let Some(top) = doc.as_object_mut() {
        if all.is_empty() {
            top.shift_remove("hooks");
        } else {
            top.insert("hooks".into(), Value::Object(all));
        }
    }
}

fn check_value(f: &CheckForm, base: Option<&Value>) -> Result<Value, String> {
    let (id, text, command) = (f.id.trim(), f.text.trim(), f.command.trim());
    if command.is_empty() {
        return Err("command: it is empty".into());
    }
    plain("command", command, 4096)?;
    plain("name", id, 64)?;
    plain("description", text, 512)?;
    let mut o = base.and_then(Value::as_object).cloned().unwrap_or_default();
    if o.is_empty() && id.is_empty() && text.is_empty() {
        return Ok(json!(command));
    }
    for (k, v) in [("id", id), ("text", text), ("command", command)] {
        if v.is_empty() {
            o.shift_remove(k);
        } else {
            o.insert(k.into(), json!(v));
        }
    }
    Ok(Value::Object(o))
}

fn check_lines(v: &Value) -> String {
    let mut out = vec![];
    for (k, label) in [("id", "name"), ("text", "description")] {
        if let Some(s) = v[k].as_str() {
            out.push(format!("{label}: {}", sanitize_for_display(s)));
        }
    }
    let command = v.as_str().or_else(|| v["command"].as_str()).unwrap_or("");
    out.push("command:".into());
    out.extend(command.lines().map(sanitize_for_display));
    out.join("\n")
}

fn change_checks(doc: &mut Value, old: Option<&Value>, new: Option<&Value>) -> Result<(), String> {
    let path = ["synt", "verification", "checks"];
    let mut list = match path.iter().try_fold(&*doc, |d, s| d.get(s)) {
        None => vec![],
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err("synt.verification.checks: it is not a list in the file".into()),
    };
    match old {
        Some(o) => {
            let i = list.iter().position(|x| x == o).ok_or(GONE)?;
            match new {
                Some(n) => list[i] = n.clone(),
                None => {
                    list.remove(i);
                }
            }
        }
        None => list.extend(new.cloned()),
    }
    let value = (!list.is_empty()).then_some(Value::Array(list));
    apply(doc, &path, value).map_err(|e| e.to_string())
}

/// The keys of `synt.notify` the form writes; others in the file stay.
fn notify_values(f: &NotifyForm, guard: &Guard) -> Result<Vec<(&'static str, Value)>, String> {
    let mut out = vec![("kind", json!(f.kind))];
    match f.kind.as_str() {
        "desktop" => {}
        "command" => {
            let argv: Vec<&str> = f.command.lines().filter(|l| !l.is_empty()).collect();
            if argv.is_empty() || argv.len() > 64 {
                return Err("command: 1 to 64 lines, the program first".into());
            }
            for (i, a) in argv.iter().enumerate() {
                plain("command", a, 4096)?;
                // `--out=rel/file` names the file after the `=`
                let reaches = a
                    .split('=')
                    .enumerate()
                    .any(|(n, part)| guard.names(part, i == 0 && n == 0));
                if reaches {
                    return Err(format!(
                        "command: line {} points into the workspace or names a relative path; use absolute files outside it",
                        i + 1
                    ));
                }
            }
            out.push(("command", json!(argv)));
        }
        _ => return Err("kind: command or desktop".into()),
    }
    let timeout = match f.timeout.trim() {
        "" => Value::Null,
        t => json!(
            t.parse::<u64>()
                .ok()
                .filter(|t| (1..=60).contains(t))
                .ok_or("timeout: whole seconds from 1 to 60")?
        ),
    };
    out.push(("timeout_secs", timeout));
    out.push(("network", json!(f.network)));
    out.push(("include_text", json!(f.include_text)));
    Ok(out)
}

fn notify_lines(values: &[(&'static str, Value)]) -> String {
    let mut out = vec![];
    for (k, v) in values {
        match (*k, v) {
            ("command", Value::Array(a)) => {
                for (i, x) in a.iter().enumerate() {
                    let what = if i == 0 { "program" } else { "argument" };
                    out.push(format!("{what}: {x}"));
                }
            }
            (_, Value::Null) => out.push(format!("{k}: default")),
            _ => out.push(format!("{k}: {v}")),
        }
    }
    out.join("\n")
}

type Change = Box<dyn Fn(&mut Value) -> Result<(), String>>;

/// A change checked and ready to be applied to the user file.
struct Plan {
    question: Question,
    edit: Change,
}

impl SettingsStore {
    pub(crate) fn guard(&self) -> Guard {
        let extra: Vec<PathBuf> = self
            .entry("permissions.additionalDirectories")
            .and_then(|e| e.value.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(PathBuf::from))
            .collect();
        Guard::new(&self.cwd, &self.user_home, &extra)
    }

    /// The managed file sets `path`: a user edit would have no effect.
    fn managed_has(&self, path: &[&str]) -> bool {
        self.layers(path)
            .iter()
            .any(|(o, _)| *o == crate::Origin::Managed)
    }

    fn plan(&self, c: &Compound) -> Result<Plan, SetError> {
        let guard = self.guard();
        let bad = |key: &str| {
            let key = key.to_string();
            move |why: String| SetError::Invalid {
                key: key.clone(),
                why,
            }
        };
        match c {
            Compound::Hook { old, new } => {
                let key = "hooks";
                let new = new
                    .as_ref()
                    .map(|f| {
                        // the old entry's unknown keys come along
                        let h = hook_entry(f, old.as_ref().map(|o| &o.hook), &guard)?;
                        Ok((f.event.clone(), f.matcher.trim().to_string(), h))
                    })
                    .transpose()
                    .map_err(bad(key))?;
                let mut detail = vec![];
                if let Some(o) = old {
                    if new.is_some() {
                        detail.push("replaces:".to_string());
                    }
                    detail.push(hook_lines(&o.event, o.group["matcher"].as_str(), &o.hook));
                }
                if let Some((event, matcher, h)) = &new {
                    if old.is_some() {
                        detail.push("with:".to_string());
                    }
                    detail.push(hook_lines(event, Some(matcher), h));
                }
                let reason = match &new {
                    Some((event, ..)) => format!(
                        "This command will run with your rights, outside the sandbox, on every matching {event} in new sessions, in every project. It runs in the session's folder, so tools such as npm, make or python -m run that project's code"
                    ),
                    None => {
                        "This hook will no longer run; if it was a safeguard, nothing replaces it"
                            .into()
                    }
                };
                let label = if new.is_some() {
                    "this hook"
                } else {
                    "hooks (remove one)"
                };
                let old = old.clone();
                Ok(Plan {
                    question: Question {
                        key,
                        label,
                        reason,
                        detail: detail.join("\n"),
                        confirm: true,
                    },
                    edit: Box::new(move |doc| change_hooks(doc, old.as_ref(), new.as_ref())),
                })
            }
            Compound::Check { old, new } => {
                let key = "synt.verification.checks";
                if self.managed_has(&["synt", "verification", "checks"]) {
                    return Err(SetError::Locked { key: key.into() });
                }
                let new = new
                    .as_ref()
                    .map(|f| check_value(f, old.as_ref()))
                    .transpose()
                    .map_err(bad(key))?;
                let reason = match &new {
                    Some(_) => {
                        "This command runs as a required check when the agent verifies a task, with the session's sandbox"
                    }
                    None => "A task will no longer have to pass this check",
                };
                let mut detail = vec![];
                if let Some(o) = old {
                    if new.is_some() {
                        detail.push("replaces:".to_string());
                    }
                    detail.push(check_lines(o));
                }
                if let Some(n) = &new {
                    if old.is_some() {
                        detail.push("with:".to_string());
                    }
                    detail.push(check_lines(n));
                }
                let old = old.clone();
                Ok(Plan {
                    question: Question {
                        key,
                        label: "the required checks",
                        reason: reason.into(),
                        detail: detail.join("\n"),
                        confirm: true,
                    },
                    edit: Box::new(move |doc| change_checks(doc, old.as_ref(), new.as_ref())),
                })
            }
            Compound::Login { old, new, pasted } => {
                let key = "synt.browser.secrets";
                let name = match (old, new) {
                    (Some((n, _)), Some(f)) if *n != f.name => {
                        return Err(bad(key)("a login is not renamed; add another".into()));
                    }
                    (Some((n, _)), _) => n.clone(),
                    (None, Some(f)) => f.name.clone(),
                    (None, None) => return Err(bad(key)("nothing to change".into())),
                };
                let old = old.as_ref().map(|(_, v)| v.clone());
                let new = new
                    .as_ref()
                    .map(|f| login_entry(f, old.as_ref(), *pasted, &guard))
                    .transpose()
                    .map_err(bad(key))?;
                // an approval stays only for an address the login is still bound to and a field
                // that did not widen
                let field = |e: &Value| e["field_kind"].as_str().map(String::from);
                let stays = old
                    .as_ref()
                    .zip(new.as_ref())
                    .is_some_and(|(o, (n, _))| field(o).is_none() || field(o) == field(n));
                let keeps: Box<dyn Fn(&str) -> bool> = match &new {
                    Some((_, spec)) if stays => {
                        let spec = spec.clone();
                        Box::new(move |o| synthesis_browser::secret::origin_allowed(o, &spec))
                    }
                    _ => Box::new(|_| false),
                };
                let mut approvals = vec![];
                for a in self.user_doc(key)?["synt"]["browser"]["approved"]["secrets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|a| a["secret"].as_str() == Some(name.as_str()))
                {
                    let o = a["origin"].as_str().unwrap_or("?");
                    let what = if keeps(o) {
                        "stays pre-approved (typed without asking you)"
                    } else {
                        "pre-approval removed"
                    };
                    approvals.push(format!("{what}: {}", sanitize_for_display(o)));
                }
                let (reason, mut detail) = match (&new, &old) {
                    (Some((e, _)), _) => (
                        "The agent will be able to have this value typed into pages of these addresses (it never sees the value)",
                        login_lines(&name, e, *pasted),
                    ),
                    (None, Some(e)) => (
                        "The login and its pre-approvals are removed, and a value saved for it is deleted",
                        login_lines(&name, e, false),
                    ),
                    (None, None) => return Err(bad(key)("nothing to change".into())),
                };
                for line in approvals {
                    detail.push('\n');
                    detail.push_str(&line);
                }
                Ok(Plan {
                    question: Question {
                        key,
                        label: "browser logins",
                        reason: reason.into(),
                        detail,
                        confirm: true,
                    },
                    edit: Box::new(move |doc| {
                        let entry = new.as_ref().map(|(e, _)| e);
                        change_entry(doc, "secrets", &name, old.as_ref(), entry)?;
                        // nor does one come back with a later login of the same name
                        retain_approvals(doc, |a| {
                            a["secret"].as_str() != Some(name.as_str())
                                || a["origin"].as_str().is_some_and(&keeps)
                        });
                        Ok(())
                    }),
                })
            }
            Compound::Profile { name, old, domains } => {
                let key = "synt.browser.profiles";
                synthesis_browser::profile::validate_name(name)
                    .map_err(|e| bad(key)(e.to_string()))?;
                let new = match domains {
                    None => None,
                    Some(text) => {
                        let mut list = vec![];
                        for d in lines(text) {
                            let d = d.to_ascii_lowercase();
                            if !synthesis_browser::profile::is_site(&d) {
                                return Err(bad(key)(format!(
                                    "{}: write a domain such as example.com, without scheme, path or *",
                                    sanitize_for_display(&d)
                                )));
                            }
                            list.push(d);
                        }
                        if list.is_empty() {
                            return Err(bad(key)("domains: give at least one".into()));
                        }
                        let mut o = old
                            .as_ref()
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        o.insert("allow_domains".into(), json!(list));
                        Some(Value::Object(o))
                    }
                };
                let mut detail = vec![format!("profile: {name}")];
                for d in new
                    .as_ref()
                    .or(old.as_ref())
                    .and_then(|v| v["allow_domains"].as_array())
                    .into_iter()
                    .flatten()
                {
                    detail.push(format!(
                        "domain (and its subdomains): {}",
                        sanitize_for_display(d.as_str().unwrap_or("?"))
                    ));
                }
                let approved = self.user_doc(key)?["synt"]["browser"]["approved"]["profiles"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(name.as_str())));
                if approved {
                    detail.push(
                        "this profile is pre-approved: the agent browses with it without asking you"
                            .into(),
                    );
                }
                let (name, old) = (name.clone(), old.clone());
                Ok(Plan {
                    question: Question {
                        key,
                        label: "browser profiles",
                        reason: "A browser signed in with this profile may also open pages of these domains".into(),
                        detail: detail.join("\n"),
                        confirm: new.is_some(),
                    },
                    edit: Box::new(move |doc| {
                        change_entry(doc, "profiles", &name, old.as_ref(), new.as_ref())
                    }),
                })
            }
            Compound::Approve { what, add } => {
                let key = "synt.browser.approved";
                let add = *add;
                let (list, value, detail) = match what {
                    Approval::Profile(name) => {
                        if add {
                            synthesis_browser::profile::validate_name(name)
                                .map_err(|e| bad(key)(e.to_string()))?;
                        }
                        (
                            "profiles",
                            json!(name),
                            format!(
                                "browse with the saved login: {}",
                                sanitize_for_display(name)
                            ),
                        )
                    }
                    Approval::Secret { secret, origin } => {
                        if add {
                            let doc = self.user_doc(key)?;
                            let bound =
                                login_spec(secret, &doc["synt"]["browser"]["secrets"][secret])
                                    .is_ok_and(|s| {
                                        synthesis_browser::secret::origin_allowed(origin, &s)
                                    });
                            if !bound {
                                return Err(bad(key)(
                                    "no login of this name is bound to this address".into(),
                                ));
                            }
                        }
                        (
                            "secrets",
                            json!({"secret": secret, "origin": origin}),
                            format!(
                                "type the login: {}\ninto: {}",
                                sanitize_for_display(secret),
                                sanitize_for_display(origin)
                            ),
                        )
                    }
                };
                Ok(Plan {
                    question: Question {
                        key,
                        label: "browser pre-approvals",
                        reason: "From now on the agent does this without asking you, also in unattended runs".into(),
                        detail,
                        confirm: add,
                    },
                    edit: Box::new(move |doc| change_approval(doc, &value, list, add)),
                })
            }
            Compound::Env { name, old, new } => {
                let key = "env";
                if self.managed_has(&["env", name]) {
                    return Err(SetError::Locked { key: key.into() });
                }
                if let Some(v) = new {
                    env_ok(name, v, &guard).map_err(bad(key))?;
                }
                let line = |v: &Value| {
                    format!(
                        "{}={}",
                        sanitize_for_display(name),
                        sanitize_for_display(&v.to_string())
                    )
                };
                let new = new.as_ref().map(|v| json!(v));
                let mut detail = vec![];
                if let Some(o) = old {
                    detail.push(format!(
                        "{}: {}",
                        if new.is_some() { "replaces" } else { "removes" },
                        line(o)
                    ));
                }
                detail.extend(new.as_ref().map(line));
                let (name, old) = (name.clone(), old.clone());
                Ok(Plan {
                    question: Question {
                        key,
                        label: "the command environment",
                        reason: "Every command of the agent, your hooks and the checks start with this environment; a variable can change which programs and code they load".into(),
                        detail: detail.join("\n"),
                        confirm: true,
                    },
                    edit: Box::new(move |doc| {
                        if doc.get("env").and_then(|e| e.get(&name)) != old.as_ref() {
                            return Err(match old {
                                Some(_) => GONE.into(),
                                None => format!("{name}: it is already set; edit it"),
                            });
                        }
                        apply(doc, &["env", &name], new.clone()).map_err(|e| e.to_string())
                    }),
                })
            }
            Compound::Notify(form) => {
                let key = "synt.notify";
                if self.managed_has(&["synt", "notify"]) {
                    return Err(SetError::Locked { key: key.into() });
                }
                let values = form
                    .as_ref()
                    .map(|f| notify_values(f, &guard))
                    .transpose()
                    .map_err(bad(key))?;
                let (reason, detail) = match &values {
                    Some(v) => (
                        "Unattended runs will start this program (sandboxed, without keys) with a JSON event on its input",
                        notify_lines(v),
                    ),
                    None => ("Notifications are turned off", "remove synt.notify".into()),
                };
                Ok(Plan {
                    question: Question {
                        key,
                        label: "notifications",
                        reason: reason.into(),
                        detail,
                        confirm: values.is_some(),
                    },
                    edit: Box::new(move |doc| {
                        let path = ["synt", "notify"];
                        let Some(values) = &values else {
                            return apply(doc, &path, None).map_err(|e| e.to_string());
                        };
                        for (k, v) in values {
                            let v = (!v.is_null()).then(|| v.clone());
                            apply(doc, &["synt", "notify", k], v).map_err(|e| e.to_string())?;
                        }
                        Ok(())
                    }),
                })
            }
        }
    }

    /// Checks `c` against the files as they are now and says what the person has to agree to.
    pub fn question(&mut self, c: &Compound) -> Result<Question, SetError> {
        self.reload();
        let plan = self.plan(c)?;
        let key = plan.question.key;
        let mut doc = self.user_doc(key)?;
        (plan.edit)(&mut doc).map_err(|why| SetError::Invalid {
            key: key.into(),
            why,
        })?;
        Ok(plan.question)
    }

    /// Writes `c` to the USER file. `confirmed`: the person agreed to [`Self::question`].
    pub fn commit(&mut self, c: &Compound, confirmed: bool) -> Result<Vec<String>, SetError> {
        self.reload();
        let plan = self.plan(c)?;
        let q = &plan.question;
        if q.confirm && !confirmed {
            return Err(SetError::NeedsConfirmation {
                key: q.key.into(),
                reason: q.reason.clone(),
            });
        }
        self.edit_user(q.key, |doc| (plan.edit)(doc).map_err(invalid))
    }
}
