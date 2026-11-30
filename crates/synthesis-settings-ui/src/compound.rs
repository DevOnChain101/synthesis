//! Settings that are not one value: hooks, verification checks and the notify command
//! (docs/specs/settings-ui.md 4.6, 4.7). Each change is made to what the USER file holds at the
//! moment of writing, names the entry it replaces as it was read (a changed entry is not written
//! over), keeps the keys it does not know, and comes with the exact text the person agrees to.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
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
    /// of a command, so a bare name is looked up on `PATH`, not in the folder.
    pub(crate) fn names(&self, w: &str, program: bool) -> bool {
        if w.is_empty() || w.contains("://") {
            return false;
        }
        if ["./", "../", ".\\", "..\\"]
            .iter()
            .any(|p| w.starts_with(p))
        {
            return true;
        }
        let p = self.expanded(w);
        if p.is_absolute() {
            return self.ws.holds(&p);
        }
        let there = self.cwd.join(&p);
        let sep = w.contains(['/', '\\']);
        (sep && there.exists()) || (!program && there.is_file())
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
            "command: `{w}` points into the workspace; a hook runs outside the sandbox, so it never runs project files. Use a program outside the workspace by its absolute path"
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
                if guard.names(a, i == 0) {
                    return Err(format!(
                        "command: line {} points into the workspace; use files outside it",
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
