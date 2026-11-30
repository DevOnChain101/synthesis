//! Effective values with their origin, and the one write path: `set` / `unset` change the USER
//! settings file only, through `edit_json_atomic` (temp file + rename, mode kept, 0600 when new).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use synthesis_config::{Env, LoadContext, ProjectTrust};
use synthesis_harness::{AutoCompact, ShellSettings, ToolSearchMode};
use synthesis_settings::{
    UiSettings, edit_json_atomic, load_settings_layers, local_settings_path, read_json,
};

use crate::schema::{
    Edit, Field, Kind, ListItem, Scope, SettingsSchema, merge_price, validate_item, validate_kind,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Default,
    User,
    Project,
    Local,
    /// The `--settings <file>` layer.
    Flag,
    Managed,
}

/// One field as the UI shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    /// In force now (the default when no layer sets it; `Null` when there is none).
    pub value: Value,
    pub origin: Origin,
    /// What the USER file itself holds, even when a higher layer wins.
    pub user_value: Option<Value>,
    /// Layers that hold the key but cannot set it, with the reason.
    pub refused: Vec<(Origin, String)>,
    /// Entries in force from other files than the user's (union lists): shown, never edited.
    pub others: Vec<(Origin, String)>,
}

/// One change of one entry of a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListEdit {
    Add(String),
    Remove(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetError {
    UnknownKey(String),
    NotEditable {
        key: String,
        reason: String,
    },
    NeedsConfirmation {
        key: String,
        reason: String,
    },
    /// The managed file sets it; a user edit would have no effect.
    Locked {
        key: String,
    },
    Invalid {
        key: String,
        why: String,
    },
    Io {
        key: String,
        msg: String,
    },
}

impl SetError {
    /// The setting the error is about.
    pub fn key(&self) -> &str {
        match self {
            Self::UnknownKey(key)
            | Self::NotEditable { key, .. }
            | Self::NeedsConfirmation { key, .. }
            | Self::Locked { key }
            | Self::Invalid { key, .. }
            | Self::Io { key, .. } => key,
        }
    }
}

impl std::fmt::Display for SetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKey(k) => write!(f, "{k}: not a setting"),
            Self::NotEditable { key, reason } => write!(f, "{key}: not editable here: {reason}"),
            Self::NeedsConfirmation { key, reason } => {
                write!(f, "{key}: needs confirmation: {reason}")
            }
            Self::Locked { key } => write!(f, "{key}: set by the managed settings file"),
            Self::Invalid { key, why } => write!(f, "{key}: {why}"),
            Self::Io { key, msg } => write!(f, "{key}: {msg}"),
        }
    }
}
impl std::error::Error for SetError {}

struct Layer {
    origin: Origin,
    doc: Option<Value>,
}

pub struct SettingsStore {
    pub schema: SettingsSchema,
    pub entries: Vec<Entry>,
    /// Loader diagnostics (value-free) of the last load or write.
    pub diagnostics: Vec<String>,
    /// Files that exist but cannot be used (the CLI refuses to start with these).
    pub errors: Vec<String>,
    user_path: PathBuf,
    pub(crate) cwd: PathBuf,
    pub(crate) user_home: PathBuf,
    /// The files as last read, in load order.
    docs: Vec<(Origin, Value)>,
    managed: PathBuf,
    flag: Option<PathBuf>,
    trust: ProjectTrust,
}

impl SettingsStore {
    /// `managed`: the organisation file (`synthesis_settings::managed_settings_path()` in the
    /// app); `flag`: the `--settings` file when the session was started with one.
    pub fn open(
        ctx: &LoadContext<'_>,
        trust: ProjectTrust,
        managed: &Path,
        flag: Option<&Path>,
    ) -> Self {
        let mut s = SettingsStore {
            schema: SettingsSchema::new(),
            entries: vec![],
            diagnostics: vec![],
            errors: vec![],
            user_path: ctx.synthesis_home.join("settings.json"),
            cwd: ctx.cwd.to_path_buf(),
            user_home: ctx.user_home.to_path_buf(),
            docs: vec![],
            managed: managed.to_path_buf(),
            flag: flag.map(Path::to_path_buf),
            trust,
        };
        s.reload();
        s
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    /// Reads every layer again (after a write, or when a file changed on disk).
    pub fn reload(&mut self) {
        let env = Env::default();
        let ctx = LoadContext {
            cwd: &self.cwd,
            synthesis_home: self.user_path.parent().unwrap_or(Path::new(".")),
            user_home: &self.user_home,
            env: &env,
        };
        let loaded = load_settings_layers(&ctx, self.trust, &self.managed, self.flag.as_deref());
        self.diagnostics = loaded.diagnostics;
        self.errors = loaded.errors;
        let root = loaded.project_root;
        let mut paths = vec![
            (Origin::User, self.user_path.clone()),
            (Origin::Project, root.join(".synt").join("settings.json")),
            (Origin::Local, local_settings_path(&root)),
        ];
        if let Some(f) = &self.flag {
            paths.push((Origin::Flag, f.clone()));
        }
        paths.push((Origin::Managed, self.managed.clone()));
        let layers: Vec<Layer> = paths
            .into_iter()
            .map(|(origin, p)| Layer {
                origin,
                doc: read_json(&p, "settings").ok().flatten(),
            })
            .collect();
        let trusted = self.trust == ProjectTrust::Trusted;
        self.entries = self
            .schema
            .fields
            .iter()
            .map(|f| entry_of(f, &layers, trusted))
            .collect();
        self.docs = layers
            .into_iter()
            .filter_map(|l| Some((l.origin, l.doc?)))
            .collect();
    }

    /// What each file holds at `path`, in load order.
    pub fn layers(&self, path: &[&str]) -> Vec<(Origin, &Value)> {
        self.docs
            .iter()
            .filter_map(|(o, d)| Some((*o, path.iter().try_fold(d, |d, s| d.get(s))?)))
            .collect()
    }

    /// The user file as it is now (empty when there is none).
    pub(crate) fn user_doc(&self, key: &str) -> Result<Value, SetError> {
        match read_json(&self.user_path, "user settings") {
            Ok(d) => Ok(d.unwrap_or_else(|| Value::Object(Map::new()))),
            Err(msg) => Err(SetError::Io {
                key: key.into(),
                msg,
            }),
        }
    }

    /// One atomic change of the user file; an `InvalidInput` error is the change's refusal.
    pub(crate) fn edit_user(
        &mut self,
        key: &str,
        edit: impl FnMut(&mut Value) -> std::io::Result<()>,
    ) -> Result<Vec<String>, SetError> {
        edit_json_atomic(&self.user_path, "user settings", edit).map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidInput => SetError::Invalid {
                key: key.into(),
                why: e.to_string(),
            },
            _ => SetError::Io {
                key: key.into(),
                msg: e.to_string(),
            },
        })?;
        self.reload();
        Ok(self.diagnostics.clone())
    }

    /// Why the UI must not offer an edit, or `None` when `set` can be tried.
    pub fn read_only_reason(&self, key: &str) -> Option<String> {
        let f = self.schema.field(key)?;
        match f.edit {
            Edit::No(r) => Some(r.into()),
            _ if !f.union() && self.entry(key).is_some_and(|e| e.origin == Origin::Managed) => {
                Some("set by the managed settings file".into())
            }
            _ => None,
        }
    }

    /// Writes `value` at `key` in the USER settings file. Returns the loader diagnostics after the
    /// write. Keys that need confirmation are refused here; see [`Self::set_confirmed`].
    pub fn set(&mut self, key: &str, value: Value) -> Result<Vec<String>, SetError> {
        self.write(key, Some(value), false)
    }

    /// [`Self::set`] after the person confirmed the [`Edit::Confirm`] reason.
    pub fn set_confirmed(&mut self, key: &str, value: Value) -> Result<Vec<String>, SetError> {
        self.write(key, Some(value), true)
    }

    /// The confirmed change of one `synt.pricing` row (see [`merge_price`]), made to the table the
    /// file holds at the moment of writing: rows changed elsewhere meanwhile stay.
    pub fn set_price_confirmed(&mut self, change: &Value) -> Result<Vec<String>, SetError> {
        let key = "synt.pricing";
        let bad = |why: String| SetError::Invalid {
            key: key.into(),
            why,
        };
        self.reload();
        if self.entry(key).is_some_and(|e| e.origin == Origin::Managed) {
            return Err(SetError::Locked { key: key.into() });
        }
        edit_json_atomic(&self.user_path, "user settings", |doc| {
            let mut table = match doc.pointer("/synt/pricing") {
                None => Map::new(),
                Some(Value::Object(t)) => t.clone(),
                Some(_) => return Err(invalid(format!("{key}: it is not a table"))),
            };
            merge_price(&mut table, change);
            let table = Value::Object(table);
            validate_kind(Kind::Prices, &table).map_err(invalid)?;
            if has_secret_literal(&table) {
                return Err(invalid(
                    "looks like a credential; settings never hold credentials".into(),
                ));
            }
            apply(doc, &["synt", "pricing"], Some(table))
        })
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidInput => bad(e.to_string()),
            _ => SetError::Io {
                key: key.into(),
                msg: e.to_string(),
            },
        })?;
        self.reload();
        Ok(self.diagnostics.clone())
    }

    /// The `read_tools` / `write_tools` lists of one MCP server in the USER file.
    pub fn server_tools(&self, server: &str) -> (Vec<String>, Vec<String>) {
        let doc = read_json(&self.user_path, "settings").ok().flatten();
        let list = |k: &str| -> Vec<String> {
            doc.as_ref()
                .and_then(|d| d["synt"]["mcp"]["servers"][server][k].as_array())
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        };
        (list("read_tools"), list("write_tools"))
    }

    /// Replaces both tool lists of one server; its other keys stay. A tool added to `read_tools`
    /// or taken from `write_tools` weakens the read-before-write guard and needs `confirmed`.
    pub fn set_server_tools(
        &mut self,
        server: &str,
        read: &[String],
        write: &[String],
        confirmed: bool,
    ) -> Result<Vec<String>, SetError> {
        let key = "synt.mcp.servers";
        let bad = |why: &str| SetError::Invalid {
            key: key.into(),
            why: why.into(),
        };
        if !synthesis_mcp::valid_server_name(server) {
            return Err(bad("invalid server name"));
        }
        if read.iter().chain(write).any(|t| {
            t.is_empty()
                || t.len() > 128
                || !t
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-./:".contains(&b))
        }) {
            return Err(bad("a tool name is letters, digits and _ - . / :"));
        }
        let (old_read, old_write) = self.server_tools(server);
        let weaker = read.iter().any(|t| !old_read.contains(t))
            || old_write.iter().any(|t| !write.contains(t));
        if weaker && !confirmed {
            return Err(SetError::NeedsConfirmation {
                key: key.into(),
                reason: "a tool treated as read-only may write without having read first".into(),
            });
        }
        edit_json_atomic(&self.user_path, "user settings", |doc| {
            for (name, list) in [("read_tools", read), ("write_tools", write)] {
                let value = (!list.is_empty()).then(|| serde_json::json!(list));
                apply(doc, &["synt", "mcp", "servers", server, name], value)?;
            }
            Ok(())
        })
        .map_err(|e| SetError::Io {
            key: key.into(),
            msg: e.to_string(),
        })?;
        self.reload();
        Ok(self.diagnostics.clone())
    }

    /// Removes `key` from the USER file (back to the default or a lower layer). A permission or
    /// auto mode key needs [`Self::unset_confirmed`]: going back can widen what runs.
    pub fn unset(&mut self, key: &str) -> Result<Vec<String>, SetError> {
        // nor may a reset drop safeguards whose removal one by one is asked about
        let guarded = self
            .schema
            .field(key)
            .is_some_and(|f| f.confirm_remove.is_some());
        if guarded || resets_need_confirmation(key) {
            return Err(SetError::NeedsConfirmation {
                key: key.into(),
                reason: "going back to the default can change what runs without asking".into(),
            });
        }
        self.write(key, None, true)
    }

    /// [`Self::unset`] after the person confirmed it.
    pub fn unset_confirmed(&mut self, key: &str) -> Result<Vec<String>, SetError> {
        self.write(key, None, true)
    }

    /// Adds or removes one entry of a list in the USER file, applied to the list the file holds at
    /// the moment of writing: entries of other files are never copied into it.
    pub fn edit_list(
        &mut self,
        key: &str,
        edit: &ListEdit,
        confirmed: bool,
    ) -> Result<Vec<String>, SetError> {
        let bad = |why: String| SetError::Invalid {
            key: key.into(),
            why,
        };
        let f = self
            .schema
            .field(key)
            .ok_or_else(|| SetError::UnknownKey(key.into()))?
            .clone();
        let Kind::List(item) = f.kind else {
            return Err(bad("is not a list".into()));
        };
        if let Edit::No(r) = f.edit {
            return Err(SetError::NotEditable {
                key: key.into(),
                reason: r.into(),
            });
        }
        self.reload();
        if !f.union() && self.entry(key).is_some_and(|e| e.origin == Origin::Managed) {
            return Err(SetError::Locked { key: key.into() });
        }
        // checked before the question: no confirmation is asked for an entry that cannot be saved
        if let ListEdit::Add(s) = edit {
            validate_item(item, s).map_err(bad)?;
            if has_secret_literal(&Value::String(s.clone())) {
                return Err(bad(
                    "looks like a credential; settings never hold credentials".into(),
                ));
            }
        }
        if let Some(r) = f.list_confirm(matches!(edit, ListEdit::Add(_)))
            && !confirmed
        {
            return Err(SetError::NeedsConfirmation {
                key: key.into(),
                reason: r.into(),
            });
        }
        let path: Vec<&str> = f.path().collect();
        // an auto mode list replaces the built-in one: a first entry keeps it
        let built_in = key.starts_with("autoMode.");
        edit_json_atomic(&self.user_path, "user settings", |doc| {
            let found = path.iter().try_fold(&*doc, |d, seg| d.get(seg));
            let mut list = match found {
                None if matches!(edit, ListEdit::Remove(_)) => return Ok(()),
                None if built_in => vec![Value::String(DEFAULTS.into())],
                None => vec![],
                Some(Value::Array(a)) => a.clone(),
                Some(_) => return Err(invalid(format!("{key}: it is not a list"))),
            };
            match edit {
                ListEdit::Add(s) => {
                    if !list.iter().any(|x| x.as_str() == Some(s)) {
                        list.push(Value::String(s.clone()));
                    }
                }
                ListEdit::Remove(s) => list.retain(|x| x.as_str() != Some(s)),
            }
            let only_default = built_in && list.len() == 1 && list[0] == DEFAULTS;
            apply(doc, &path, (!only_default).then_some(Value::Array(list)))?;
            check_loaders(doc, key)
        })
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidInput => bad(e.to_string()),
            _ => SetError::Io {
                key: key.into(),
                msg: e.to_string(),
            },
        })?;
        self.reload();
        Ok(self.diagnostics.clone())
    }

    fn write(
        &mut self,
        key: &str,
        value: Option<Value>,
        confirmed: bool,
    ) -> Result<Vec<String>, SetError> {
        let bad = |why: String| SetError::Invalid {
            key: key.into(),
            why,
        };
        let f = self
            .schema
            .field(key)
            .ok_or_else(|| SetError::UnknownKey(key.into()))?
            .clone();
        if f.kind == Kind::Editor {
            return Err(SetError::NotEditable {
                key: key.into(),
                reason: "it is changed in its own editor".into(),
            });
        }
        if let Edit::No(r) = f.edit {
            return Err(SetError::NotEditable {
                key: key.into(),
                reason: r.into(),
            });
        }
        if !f.union() && self.entry(key).is_some_and(|e| e.origin == Origin::Managed) {
            return Err(SetError::Locked { key: key.into() });
        }
        let ask = |r: &str| SetError::NeedsConfirmation {
            key: key.into(),
            reason: r.into(),
        };
        // a price row is a change, not the table: its caller checked it, `set_price_confirmed` again
        if let Edit::Confirm(r) = f.edit
            && !confirmed
            && f.kind == Kind::Prices
        {
            return Err(ask(r));
        }
        // rules and folders change one entry at a time, so that removing one is asked about
        if value.is_some()
            && matches!(
                f.kind,
                Kind::List(ListItem::Rule { .. } | ListItem::Directory)
            )
        {
            return Err(SetError::NotEditable {
                key: key.into(),
                reason: "its entries are added and removed one at a time".into(),
            });
        }
        if let Some(v) = &value {
            validate_kind(f.kind, v).map_err(bad)?;
            if has_secret_literal(v) {
                return Err(bad(
                    "looks like a credential; settings never hold credentials".into(),
                ));
            }
        }
        // the loaders ignore a model name with blanks; the conductor wants provider/model
        if matches!(
            key,
            "synt.conductor.model" | "synt.orchestrator.planner.model"
        ) && let Some(m) = value.as_ref().and_then(Value::as_str)
            && (m.len() > 200
                || m.chars()
                    .any(|c| c.is_whitespace() || synthesis_config::is_invisible_or_blank(c))
                || (key == "synt.conductor.model" && !m.contains('/')))
        {
            return Err(bad("write a model as provider/model, without spaces".into()));
        }
        if let (Kind::Program, Some(p)) = (f.kind, value.as_ref().and_then(Value::as_str)) {
            self.guard().program(p).map_err(bad)?;
        }
        // asked only about a value that can be saved: the question shows it
        if let Edit::Confirm(r) = f.edit
            && !confirmed
        {
            return Err(ask(r));
        }
        let path: Vec<&str> = f.path().collect();
        edit_json_atomic(&self.user_path, "user settings", |doc| {
            apply(doc, &path, value.clone())?;
            if value.is_some() {
                check_loaders(doc, key)?;
            }
            Ok(())
        })
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidInput => bad(e.to_string()),
            _ => SetError::Io {
                key: key.into(),
                msg: e.to_string(),
            },
        })?;
        self.reload();
        Ok(self.diagnostics.clone())
    }
}

/// In an `autoMode` list: the built-in list.
const DEFAULTS: &str = "$defaults";

fn resets_need_confirmation(key: &str) -> bool {
    [
        "permissions.",
        "autoMode.",
        "synt.peers.",
        "synt.conductor.",
        "synt.orchestrator.",
    ]
    .iter()
    .any(|p| key.starts_with(p))
}

pub(crate) fn invalid(msg: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, msg)
}

/// Sets (`Some`) or removes (`None`) the value at `path`, creating objects on the way. A parent
/// that exists but is not an object is an error: nothing is overwritten.
pub(crate) fn apply(doc: &mut Value, path: &[&str], value: Option<Value>) -> std::io::Result<()> {
    let (last, parents) = path.split_last().expect("a key has a segment");
    let mut cur = doc;
    for seg in parents {
        let obj = cur
            .as_object_mut()
            .ok_or_else(|| invalid(format!("{seg}: the parent is not an object")))?;
        if value.is_none() && !obj.contains_key(*seg) {
            return Ok(());
        }
        cur = obj.entry(*seg).or_insert_with(|| Value::Object(Map::new()));
    }
    let obj = cur
        .as_object_mut()
        .ok_or_else(|| invalid(format!("{last}: the parent is not an object")))?;
    match value {
        Some(v) => obj.insert((*last).into(), v),
        None => obj.shift_remove(*last),
    };
    Ok(())
}

/// The loaders' own validators on the document about to be written: a diagnostic that names the
/// key refuses the write.
fn check_loaders(doc: &Value, key: &str) -> std::io::Result<()> {
    let mut diags = UiSettings::from_settings(doc).1;
    diags.extend(AutoCompact::from_settings(doc).1);
    diags.extend(ToolSearchMode::from_settings(doc).1);
    diags.extend(ShellSettings::from_settings(doc).1);
    match diags.into_iter().find(|d| d.contains(key)) {
        Some(d) => Err(invalid(d)),
        None => Ok(()),
    }
}

/// Token-shaped text (same prefixes as the `synt mcp add` guard, which is private to
/// synthesis-app): settings written from here never hold a credential.
pub(crate) fn has_secret_literal(v: &Value) -> bool {
    const PREFIXES: [&str; 14] = [
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "AIza",
        "glpat-",
        "npm_",
        "sk_live_",
        "xoxa-",
        "xoxs-",
        "eyJ",
    ];
    match v {
        Value::String(s) => {
            let s = s.trim();
            PREFIXES
                .iter()
                .any(|p| s.starts_with(p) && s.len() >= p.len() + 8)
        }
        Value::Array(a) => a.iter().any(has_secret_literal),
        Value::Object(o) => o.values().any(has_secret_literal),
        _ => false,
    }
}

fn layer_name(o: Origin) -> &'static str {
    match o {
        Origin::Default => "default",
        Origin::User => "user settings",
        Origin::Project => "project settings",
        Origin::Local => "local settings",
        Origin::Flag => "--settings file",
        Origin::Managed => "managed settings",
    }
}

/// Mirrors the trust rules of `synthesis-settings` for the keys in the schema.
fn refusal(f: &Field, o: Origin, v: &Value, trusted: bool) -> Option<String> {
    let project = matches!(o, Origin::Project | Origin::Local);
    match f.scope {
        Scope::UserOnly if o != Origin::User => {
            Some("this key is read from the user settings file only".into())
        }
        Scope::UserManaged if !matches!(o, Origin::User | Origin::Managed) => {
            Some("this key is read from the user and managed settings files only".into())
        }
        Scope::Layered if project && !trusted => {
            Some("project not trusted: it can only add deny/ask rules and MCP disables".into())
        }
        _ if project && f.key == "permissions.defaultMode" => {
            let m = v.as_str().unwrap_or("");
            if ["auto", "bypassPermissions"].contains(&m) {
                Some(format!("{m} is not allowed from a project"))
            } else if !trusted && !["default", "manual", "plan", "dontAsk"].contains(&m) {
                Some("project not trusted: only default, manual, plan, dontAsk".into())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn entry_of(f: &Field, layers: &[Layer], trusted: bool) -> Entry {
    let mut others = vec![];
    let mut value: Option<Value> = None;
    let mut origin = Origin::Default;
    let mut refused = vec![];
    let mut user_value = None;
    for l in layers {
        let found = l.doc.as_ref().and_then(|d| lookup(d, f));
        // a layer's `autoMode` object replaces the whole section, the keys it does not name too
        if f.key.starts_with("autoMode.")
            && l.origin == Origin::Managed
            && l.doc.as_ref().is_some_and(|d| d["autoMode"].is_object())
        {
            (value, origin) = (found.cloned(), l.origin);
            continue;
        }
        let Some(v) = found else {
            continue;
        };
        if l.origin == Origin::User {
            user_value = Some(v.clone());
        }
        if let Some(why) = refusal(f, l.origin, v, trusted) {
            refused.push((l.origin, format!("{}: {why}", layer_name(l.origin))));
            continue;
        }
        if f.union()
            && l.origin != Origin::User
            && let Some(a) = v.as_array()
        {
            others.extend(
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|x| (l.origin, x.to_string())),
            );
        }
        value = match (f.union(), value.take(), v) {
            (true, Some(Value::Array(mut a)), Value::Array(b)) => {
                for x in b {
                    if !a.contains(x) {
                        a.push(x.clone());
                    }
                }
                Some(Value::Array(a))
            }
            _ => Some(v.clone()),
        };
        origin = l.origin;
    }
    Entry {
        key: f.key.clone(),
        value: value.or_else(|| f.default.clone()).unwrap_or(Value::Null),
        origin,
        user_value,
        refused,
        others,
    }
}

fn lookup<'a>(doc: &'a Value, f: &Field) -> Option<&'a Value> {
    f.path().try_fold(doc, |d, seg| d.get(seg))
}
