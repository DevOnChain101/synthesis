use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use synthesis_config::{Env, LoadContext, ProjectTrust};
use synthesis_settings_ui::{
    Edit, Kind, ListEdit, Origin, SetError, SettingsSchema, SettingsStore,
};
use tempfile::TempDir;

struct Fx {
    home: TempDir,
    proj: TempDir,
}

impl Fx {
    fn new() -> Self {
        let f = Fx {
            home: tempfile::tempdir().unwrap(),
            proj: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(f.proj.path().join(".synt")).unwrap();
        f
    }
    fn user(&self) -> std::path::PathBuf {
        self.home.path().join("settings.json")
    }
    fn managed(&self) -> std::path::PathBuf {
        self.home.path().join("managed.json")
    }
    fn write(&self, p: &Path, v: Value) {
        fs::write(p, v.to_string()).unwrap();
    }
    fn open(&self, trust: ProjectTrust) -> SettingsStore {
        let env = Env::default();
        let ctx = LoadContext {
            cwd: self.proj.path(),
            synthesis_home: self.home.path(),
            user_home: self.home.path(),
            env: &env,
        };
        SettingsStore::open(&ctx, trust, &self.managed(), None)
    }
    fn read(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.user()).unwrap()).unwrap()
    }
}

#[test]
fn every_field_has_a_unique_key_and_a_sound_default() {
    let s = SettingsSchema::new();
    for (i, f) in s.fields.iter().enumerate() {
        assert!(s.fields[..i].iter().all(|g| g.key != f.key), "{}", f.key);
        if let Some(d) = &f.default
            && !matches!(f.kind, Kind::ReadOnly)
        {
            synthesis_settings_ui::validate_kind(f.kind, d)
                .unwrap_or_else(|e| panic!("{}: {e}", f.key));
        }
        if matches!(f.kind, Kind::ReadOnly) {
            assert!(matches!(f.edit, Edit::No(_)), "{}", f.key);
        }
    }
}

#[test]
fn defaults_match_the_loaders() {
    let (tui, _) = synthesis_settings::UiSettings::from_settings(&json!({}));
    let s = SettingsSchema::new();
    assert_eq!(
        s.field("synt.tui.motion").unwrap().default,
        Some(json!(tui.motion))
    );
    assert_eq!(
        s.field("synt.tui.logo").unwrap().default,
        Some(json!("art"))
    );
    assert_eq!(
        s.field("synt.context.auto_compact_threshold")
            .unwrap()
            .default,
        Some(json!(synthesis_harness::AutoCompact::default().threshold))
    );
}

#[test]
fn round_trip_and_origin() {
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    assert_eq!(st.entry("synt.tui.motion").unwrap().origin, Origin::Default);
    assert_eq!(st.entry("synt.tui.motion").unwrap().value, json!(true));
    st.set("synt.tui.motion", json!(false)).unwrap();
    st.set("synt.context.auto_compact_threshold", json!(0.7))
        .unwrap();
    st.set("synt.mcp.toolSearch", json!("off")).unwrap();
    st.set("synt.tui.panels.mcp", json!(false)).unwrap();
    let e = st.entry("synt.tui.motion").unwrap();
    assert_eq!((&e.value, e.origin), (&json!(false), Origin::User));
    // a fresh store sees it, and the loaders agree
    let st2 = f.open(ProjectTrust::Untrusted);
    assert_eq!(
        st2.entry("synt.mcp.toolSearch").unwrap().value,
        json!("off")
    );
    let v = f.read();
    assert!(!synthesis_settings::UiSettings::from_settings(&v).0.panels[1]);
    assert_eq!(
        synthesis_harness::AutoCompact::from_settings(&v)
            .0
            .threshold,
        0.7
    );
    // unset goes back to the default
    st.unset("synt.tui.motion").unwrap();
    assert_eq!(st.entry("synt.tui.motion").unwrap().origin, Origin::Default);
}

#[test]
fn unknown_keys_and_order_are_kept() {
    let f = Fx::new();
    f.write(
        &f.user(),
        json!({"zzz": 1, "permissions": {"allow": ["Bash(ls)"]}, "synt": {"future": {"a": 1}, "tui": {"x": 2}}}),
    );
    let mut st = f.open(ProjectTrust::Untrusted);
    st.set("synt.memory.enabled", json!(false)).unwrap();
    let v = f.read();
    assert_eq!(v["zzz"], 1);
    assert_eq!(v["permissions"]["allow"], json!(["Bash(ls)"]));
    assert_eq!(v["synt"]["future"]["a"], 1);
    assert_eq!(v["synt"]["tui"]["x"], 2);
    assert_eq!(v["synt"]["memory"]["enabled"], false);
    let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["zzz", "permissions", "synt"]);
}

#[test]
fn wrong_values_are_errors_naming_the_key_and_write_nothing() {
    let f = Fx::new();
    f.write(&f.user(), json!({"a": 1}));
    let before = fs::read(f.user()).unwrap();
    let mut st = f.open(ProjectTrust::Untrusted);
    for (k, v) in [
        ("synt.tui.motion", json!("yes")),
        ("synt.tui.logo", json!("big")),
        ("synt.context.auto_compact_threshold", json!(0.99)),
        ("synt.context.auto_compact_threshold", json!("x")),
        ("synt.images.retentionDays", json!(3651)),
        ("synt.images.retentionDays", json!(-1)),
        ("synt.mcp.toolSearch", json!("maybe")),
        ("disabledMcpjsonServers", json!(["bad name"])),
        ("synt.memory.disabled_workspaces", json!("not a list")),
    ] {
        let e = st.set(k, v).unwrap_err();
        assert!(matches!(e, SetError::Invalid { .. }), "{k}: {e:?}");
        assert!(e.to_string().starts_with(k), "{e}");
    }
    assert_eq!(fs::read(f.user()).unwrap(), before);
    assert_eq!(
        st.set("nope.nothing", json!(1)),
        Err(SetError::UnknownKey("nope.nothing".into()))
    );
}

#[test]
fn a_parent_that_is_not_an_object_is_not_overwritten() {
    let f = Fx::new();
    f.write(&f.user(), json!({"synt": "oops"}));
    let before = fs::read(f.user()).unwrap();
    let mut st = f.open(ProjectTrust::Untrusted);
    assert!(st.set("synt.tui.motion", json!(false)).is_err());
    assert_eq!(fs::read(f.user()).unwrap(), before);
    // a malformed file is never replaced either
    fs::write(f.user(), "{ not json").unwrap();
    assert!(matches!(
        st.set("synt.tui.motion", json!(false)),
        Err(SetError::Io { .. })
    ));
    assert_eq!(fs::read_to_string(f.user()).unwrap(), "{ not json");
}

#[test]
fn no_temp_file_is_left_behind() {
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    st.set("synt.tui.verbose", json!(true)).unwrap();
    let _ = st.set("synt.tui.verbose", json!(3));
    let names: Vec<_> = fs::read_dir(f.home.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["settings.json"]);
}

#[cfg(unix)]
#[test]
fn a_new_file_is_0600() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    st.set("synt.tui.verbose", json!(true)).unwrap();
    assert_eq!(
        fs::metadata(f.user()).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn secret_literals_are_refused() {
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    for v in [
        json!(["sk-abcdefghijkl1234"]),
        json!(["ghp_abcdefghijkl1234"]),
    ] {
        let e = st.set("synt.memory.disabled_workspaces", v).unwrap_err();
        assert!(e.to_string().contains("credential"), "{e}");
    }
    let e = st
        .set("disabledMcpjsonServers", json!(["sk-abcdefghijkl1234"]))
        .unwrap_err();
    assert!(e.to_string().contains("credential"), "{e}");
    assert!(!f.user().exists());
}

#[test]
fn sensitive_keys_need_confirmation_and_some_are_never_editable() {
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    assert!(matches!(
        st.set("synt.shell.user_commands_unsandboxed", json!(true)),
        Err(SetError::NeedsConfirmation { .. })
    ));
    assert!(!f.user().exists());
    st.set_confirmed("synt.shell.user_commands_unsandboxed", json!(true))
        .unwrap();
    // written by their own editors, never as one value
    for k in ["hooks", "synt.verification.checks", "synt.notify.command"] {
        assert!(
            matches!(st.set(k, json!([])), Err(SetError::NotEditable { .. })),
            "{k}"
        );
    }
    for k in [
        "synt.mcp.servers",
        "enableAllProjectMcpServers",
        "synt.browser.secrets",
    ] {
        assert!(
            matches!(st.set(k, json!([])), Err(SetError::NotEditable { .. })),
            "{k}"
        );
        assert!(st.read_only_reason(k).is_some());
    }
}

#[test]
fn project_and_managed_scope() {
    let f = Fx::new();
    f.write(
        &f.proj.path().join(".synt/settings.json"),
        json!({
            "synt": {"tui": {"motion": false}, "context": {"auto_compact": false},
                     "budget": {"max_turns": 7}},
            "permissions": {"allow": ["Bash(x)"], "defaultMode": "plan"},
            "disabledMcpjsonServers": ["repo"]
        }),
    );
    f.write(
        &f.user(),
        json!({"synt": {"budget": {"max_turns": 3}}, "disabledMcpjsonServers": ["mine"]}),
    );
    f.write(
        &f.managed(),
        json!({"synt": {"mcp": {"toolSearch": "on"}}, "permissions": {"defaultMode": "dontAsk"}}),
    );
    let mut st = f.open(ProjectTrust::Untrusted);
    // user-only keys: the project copy is shown with the reason, the value is the default
    let m = st.entry("synt.tui.motion").unwrap();
    assert_eq!((&m.value, m.origin), (&json!(true), Origin::Default));
    assert_eq!(m.refused[0].0, Origin::Project);
    assert!(m.refused[0].1.contains("user settings file only"));
    // layered key from an untrusted project: refused; trusted: wins over user
    assert_eq!(st.entry("synt.budget.max_turns").unwrap().value, json!(3));
    assert_eq!(st.entry("synt.budget.max_turns").unwrap().refused.len(), 1);
    assert_eq!(st.entry("permissions.allow").unwrap().value, Value::Null);
    // tightening from an untrusted project is fine, lists are unions
    assert_eq!(
        st.entry("disabledMcpjsonServers").unwrap().value,
        json!(["mine", "repo"])
    );
    // managed beats user and locks the key
    let e = st.entry("permissions.defaultMode").unwrap();
    assert_eq!((&e.value, e.origin), (&json!("dontAsk"), Origin::Managed));
    assert_eq!(
        st.set_confirmed("permissions.defaultMode", json!("plan")),
        Err(SetError::Locked {
            key: "permissions.defaultMode".into()
        })
    );
    // a user-only key in the managed file is not read by the loader: shown refused, not locked
    assert_eq!(
        st.entry("synt.mcp.toolSearch").unwrap().refused[0].0,
        Origin::Managed
    );
    st.set("synt.mcp.toolSearch", json!("off")).unwrap();
    let t = f.open(ProjectTrust::Trusted);
    assert_eq!(t.entry("synt.budget.max_turns").unwrap().value, json!(7));
    assert_eq!(
        t.entry("synt.budget.max_turns").unwrap().origin,
        Origin::Project
    );
    assert_eq!(
        t.entry("synt.budget.max_turns").unwrap().user_value,
        Some(json!(3))
    );
    assert_eq!(
        t.entry("permissions.allow").unwrap().value,
        json!(["Bash(x)"])
    );
    // writes always go to the user file, never the project's
    let before = fs::read(f.proj.path().join(".synt/settings.json")).unwrap();
    st.set("synt.budget.max_turns", json!(9)).unwrap();
    assert_eq!(
        fs::read(f.proj.path().join(".synt/settings.json")).unwrap(),
        before
    );
    assert_eq!(f.read()["synt"]["budget"]["max_turns"], 9);
}

#[test]
fn loader_diagnostics_are_returned() {
    let f = Fx::new();
    f.write(
        &f.proj.path().join(".synt/settings.json"),
        json!({"synt": {"tui": {"motion": false}}}),
    );
    let mut st = f.open(ProjectTrust::Trusted);
    let d = st.set("synt.tui.verbose", json!(true)).unwrap();
    assert!(
        d.iter()
            .any(|m| m.contains("synt.tui is read from user settings only")),
        "{d:?}"
    );
}

#[test]
fn a_broken_file_is_reported() {
    let f = Fx::new();
    fs::write(f.user(), "{").unwrap();
    let st = f.open(ProjectTrust::Untrusted);
    assert_eq!(st.errors.len(), 1);
}

#[test]
fn every_key_belongs_to_a_named_group_of_its_tab() {
    let s = synthesis_settings_ui::SettingsSchema::new();
    for f in &s.fields {
        assert!(!f.group.is_empty(), "{} has no group", f.key);
        assert_eq!(f.group, synthesis_settings_ui::group_of(&f.key, f.section));
    }
    // the groups of a tab are few and each has rows (no empty card)
    for sec in synthesis_settings_ui::Section::ALL {
        let mut groups: Vec<&str> = s.section(sec).map(|f| f.group).collect();
        groups.dedup();
        let mut uniq = groups.clone();
        uniq.sort();
        uniq.dedup();
        assert!(uniq.len() <= 9, "{sec:?}: {uniq:?}");
    }
}

#[test]
fn the_wsl_keys_round_trip_and_a_project_file_cannot_set_them() {
    let f = Fx::new();
    f.write(
        &f.proj.path().join(".synt/settings.json"),
        json!({"synt": {"desktop": {"wsl": {"enabled": true, "distro": "Evil"}}}}),
    );
    // even a trusted project is ignored: user file only
    let mut st = f.open(ProjectTrust::Trusted);
    for (k, default) in [
        ("synt.desktop.wsl.enabled", json!(false)),
        ("synt.desktop.wsl.distro", Value::Null),
    ] {
        let e = st.entry(k).unwrap();
        assert_eq!((&e.value, e.origin), (&default, Origin::Default), "{k}");
        assert_eq!(e.refused[0].0, Origin::Project, "{k}");
    }
    st.set("synt.desktop.wsl.enabled", json!(true)).unwrap();
    st.set("synt.desktop.wsl.distro", json!("Ubuntu-24.04"))
        .unwrap();
    assert_eq!(
        f.read()["synt"]["desktop"]["wsl"],
        json!({"enabled": true, "distro": "Ubuntu-24.04"})
    );
    assert_eq!(
        st.entry("synt.desktop.wsl.distro").unwrap().value,
        json!("Ubuntu-24.04")
    );
    for bad in [json!(""), json!("-x"), json!("a\nb"), json!(3)] {
        assert!(st.set("synt.desktop.wsl.distro", bad).is_err());
    }
    assert!(st.set("synt.desktop.wsl.enabled", json!("yes")).is_err());
}

#[test]
fn the_managed_file_decides_the_wsl_keys_and_locks_them() {
    let f = Fx::new();
    f.write(
        &f.user(),
        json!({"synt": {"desktop": {"wsl": {"enabled": false, "distro": "Mine"}}}}),
    );
    f.write(
        &f.managed(),
        json!({"synt": {"desktop": {"wsl": {"enabled": true}}}}),
    );
    let mut st = f.open(ProjectTrust::Untrusted);
    let e = st.entry("synt.desktop.wsl.enabled").unwrap();
    assert_eq!((&e.value, e.origin), (&json!(true), Origin::Managed));
    assert!(e.refused.is_empty());
    // the user cannot switch it off from here, and their own key the managed file leaves alone stays theirs
    assert!(matches!(
        st.set("synt.desktop.wsl.enabled", json!(false)),
        Err(SetError::Locked { .. })
    ));
    assert_eq!(
        st.read_only_reason("synt.desktop.wsl.enabled").as_deref(),
        Some("set by the managed settings file")
    );
    let d = st.entry("synt.desktop.wsl.distro").unwrap();
    assert_eq!((&d.value, d.origin), (&json!("Mine"), Origin::User));
    // a --settings file never sets them
    let flag = f.home.path().join("flag.json");
    f.write(
        &flag,
        json!({"synt": {"desktop": {"wsl": {"enabled": false}}}}),
    );
    let env = Env::default();
    let ctx = LoadContext {
        cwd: f.proj.path(),
        synthesis_home: f.home.path(),
        user_home: f.home.path(),
        env: &env,
    };
    let st = SettingsStore::open(&ctx, ProjectTrust::Untrusted, &f.managed(), Some(&flag));
    let e = st.entry("synt.desktop.wsl.enabled").unwrap();
    assert_eq!(e.value, json!(true));
    assert!(e.refused.iter().any(|(o, _)| *o == Origin::Flag));
}

#[test]
fn a_price_row_change_is_made_to_the_table_the_file_holds_when_written() {
    let f = Fx::new();
    let row = |i: u64| json!({"input_per_mtok": i, "output_per_mtok": i});
    f.write(&f.user(), json!({"synt": {"pricing": {"a/one": row(1)}}}));
    let mut s = f.open(ProjectTrust::Untrusted);
    // another writer adds a row and a long-context field after the store was read
    f.write(
        &f.user(),
        json!({"synt": {"pricing": {"a/one": row(1), "a/two": row(2),
            "a/three": {"input_per_mtok": 3, "output_per_mtok": 3, "long_above_tokens": 9}}}}),
    );
    s.set_price_confirmed(&json!({"model": "a/three", "row": {"input_per_mtok": 4,
        "output_per_mtok": 5, "cache_read_per_mtok": null}}))
        .unwrap();
    s.set_price_confirmed(&json!({"model": "a/one", "row": null}))
        .unwrap();
    assert_eq!(
        f.read()["synt"]["pricing"],
        json!({"a/two": row(2),
            "a/three": {"input_per_mtok": 4, "output_per_mtok": 5, "long_above_tokens": 9}})
    );
    // a row the engine could not use is not written
    assert!(
        s.set_price_confirmed(&json!({"model": "a/bad", "row": {"input_per_mtok": 1}}))
            .is_err()
    );
    assert!(f.read()["synt"]["pricing"].get("a/bad").is_none());
}

fn add(s: &str) -> ListEdit {
    ListEdit::Add(s.into())
}

fn remove(s: &str) -> ListEdit {
    ListEdit::Remove(s.into())
}

#[test]
fn an_allow_rule_needs_the_confirmation_and_a_deny_rule_only_to_leave() {
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    let asks = |r: Result<Vec<String>, SetError>| {
        assert!(
            matches!(r, Err(SetError::NeedsConfirmation { .. })),
            "{r:?}"
        );
    };
    asks(st.edit_list("permissions.allow", &add("Bash(ls)"), false));
    asks(st.edit_list(
        "permissions.additionalDirectories",
        &add(f.proj.path().to_str().unwrap()),
        false,
    ));
    assert!(!f.user().exists());
    st.edit_list("permissions.allow", &add("Bash(ls)"), true)
        .unwrap();
    st.edit_list("permissions.deny", &add("Bash(rm:*)"), false)
        .unwrap();
    st.edit_list("permissions.ask", &add("Edit"), false)
        .unwrap();
    // taking a safeguard away asks; taking a grant away does not
    asks(st.edit_list("permissions.deny", &remove("Bash(rm:*)"), false));
    asks(st.edit_list("permissions.ask", &remove("Edit"), false));
    asks(st.edit_list("synt.secrets.deny", &remove("*.pfx"), false));
    st.edit_list("permissions.allow", &remove("Bash(ls)"), false)
        .unwrap();
    st.edit_list("permissions.deny", &remove("Bash(rm:*)"), true)
        .unwrap();
    let v = f.read();
    assert_eq!(
        v["permissions"],
        json!({"allow": [], "deny": [], "ask": ["Edit"]})
    );
    // never as a whole list: that would remove entries without a question
    for k in [
        "permissions.allow",
        "permissions.deny",
        "permissions.additionalDirectories",
    ] {
        assert!(
            matches!(
                st.set_confirmed(k, json!([])),
                Err(SetError::NotEditable { .. })
            ),
            "{k}"
        );
    }
    // and going back to the default asks too
    asks(st.unset("permissions.ask"));
    asks(st.unset("synt.secrets.deny"));
    asks(st.unset("disabledMcpjsonServers"));
    assert_eq!(f.read()["permissions"]["ask"], json!(["Edit"]));
}

#[test]
fn a_refused_rule_or_folder_writes_nothing_and_says_why() {
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    for (k, v, why) in [
        ("permissions.allow", "Bash(", "write it as Tool"),
        ("permissions.allow", "mcp__*", "one MCP server"),
        ("permissions.deny", "WebFetch(example.com)", "domain:"),
        ("permissions.deny", "Bash(ls\u{202e})", "invisible"),
        ("permissions.additionalDirectories", "relative", "absolute"),
        (
            "permissions.additionalDirectories",
            "/no/such/folder/here",
            "existing",
        ),
    ] {
        // before any question, confirmed or not
        for confirmed in [false, true] {
            let r = st.edit_list(k, &add(v), confirmed);
            match r {
                Err(SetError::Invalid { why: w, .. }) => assert!(w.contains(why), "{v}: {w}"),
                other => panic!("{v}: {other:?}"),
            }
        }
    }
    let v = fs::read_to_string(f.user()).unwrap_or_default();
    assert!(!v.contains("mcp__*") && !v.contains("relative"), "{v}");
}

#[test]
fn rules_of_other_files_are_never_copied_into_the_user_file_and_managed_ones_stay() {
    let f = Fx::new();
    f.write(
        &f.proj.path().join(".synt/settings.json"),
        json!({"permissions": {"allow": ["Bash(project)"], "deny": ["Bash(proj-deny)"]}}),
    );
    f.write(
        &f.managed(),
        json!({"permissions": {"deny": ["Bash(curl:*)"], "allow": ["Read"]}}),
    );
    f.write(
        &f.user(),
        json!({"permissions": {"deny": ["Bash(mine)"], "other": 1}}),
    );
    let mut st = f.open(ProjectTrust::Trusted);
    let others = &st.entry("permissions.deny").unwrap().others;
    assert!(
        others.contains(&(Origin::Managed, "Bash(curl:*)".into())),
        "{others:?}"
    );
    assert!(others.contains(&(Origin::Project, "Bash(proj-deny)".into())));
    // a managed rule in the same list does not lock the person's own, and stays whatever they do
    assert_eq!(st.read_only_reason("permissions.deny"), None);
    st.edit_list("permissions.deny", &remove("Bash(curl:*)"), true)
        .unwrap();
    st.edit_list("permissions.allow", &add("Bash(curl:*)"), true)
        .unwrap();
    st.edit_list("permissions.deny", &add("Edit"), false)
        .unwrap();
    let v = f.read();
    assert_eq!(v["permissions"]["deny"], json!(["Bash(mine)", "Edit"]));
    assert_eq!(v["permissions"]["allow"], json!(["Bash(curl:*)"]));
    assert_eq!(v["permissions"]["other"], 1);
    let env = Env::default();
    let loaded = synthesis_settings::load_settings_with_managed(
        &LoadContext {
            cwd: f.proj.path(),
            synthesis_home: f.home.path(),
            user_home: f.home.path(),
            env: &env,
        },
        ProjectTrust::Trusted,
        &f.managed(),
    );
    assert!(
        loaded
            .permissions
            .deny
            .contains(&"Bash(curl:*)".to_string())
    );
    // an untrusted project's allow rule is not in force and not shown as such
    let u = f.open(ProjectTrust::Untrusted);
    assert!(
        !u.entry("permissions.allow")
            .unwrap()
            .others
            .iter()
            .any(|(o, _)| *o == Origin::Project)
    );
}

#[test]
fn auto_mode_lists_keep_the_built_in_list_and_every_change_asks() {
    let f = Fx::new();
    let mut st = f.open(ProjectTrust::Untrusted);
    assert!(matches!(
        st.edit_list("autoMode.hard_deny", &add("never push"), false),
        Err(SetError::NeedsConfirmation { .. })
    ));
    st.edit_list("autoMode.hard_deny", &add("never push"), true)
        .unwrap();
    assert_eq!(
        f.read()["autoMode"]["hard_deny"],
        json!(["$defaults", "never push"])
    );
    assert!(matches!(
        st.edit_list("autoMode.hard_deny", &remove("never push"), false),
        Err(SetError::NeedsConfirmation { .. })
    ));
    // back to the built-in list alone: the key goes
    st.edit_list("autoMode.hard_deny", &remove("never push"), true)
        .unwrap();
    assert_eq!(f.read()["autoMode"], json!({}));
    assert!(matches!(
        st.set("autoMode.classifyAllShell", json!(true)),
        Err(SetError::NeedsConfirmation { .. })
    ));
    st.set_confirmed("autoMode.model", json!("anthropic/claude"))
        .unwrap();
    assert!(st.unset("autoMode.model").is_err());
    st.unset_confirmed("autoMode.model").unwrap();
    // a project file cannot set auto mode
    f.write(
        &f.proj.path().join(".synt/settings.json"),
        json!({"autoMode": {"allow": ["all"]}}),
    );
    let t = f.open(ProjectTrust::Trusted);
    assert_eq!(t.entry("autoMode.allow").unwrap().value, Value::Null);
}

#[test]
fn a_managed_auto_mode_or_read_block_locks_the_whole_of_it() {
    let f = Fx::new();
    f.write(&f.user(), json!({"autoMode": {"hard_deny": ["mine"]}}));
    f.write(
        &f.managed(),
        json!({"autoMode": {"allow": ["org"]}, "permissions": {"blockReadsOutsideWorkingDirectories": true}}),
    );
    let mut st = f.open(ProjectTrust::Untrusted);
    // the managed object replaces the section, the keys it does not name too
    for k in [
        "autoMode.allow",
        "autoMode.hard_deny",
        "autoMode.model",
        "autoMode.classifyAllShell",
    ] {
        assert_eq!(st.entry(k).unwrap().origin, Origin::Managed, "{k}");
        assert!(st.read_only_reason(k).is_some(), "{k}");
    }
    assert_eq!(st.entry("autoMode.hard_deny").unwrap().value, Value::Null);
    assert!(matches!(
        st.edit_list("autoMode.allow", &add("x"), true),
        Err(SetError::Locked { .. })
    ));
    assert!(matches!(
        st.set_confirmed(
            "permissions.blockReadsOutsideWorkingDirectories",
            json!(false)
        ),
        Err(SetError::Locked { .. })
    ));
}

#[test]
fn mcp_approvals_passthrough_and_tool_lists_ask_before_they_widen() {
    let f = Fx::new();
    f.write(
        &f.user(),
        json!({"synt": {"mcp": {"servers": {"docs": {"network": "full"}}}}}),
    );
    let mut st = f.open(ProjectTrust::Trusted);
    let hash = "a".repeat(24);
    for (k, v) in [
        ("enabledMcpjsonServers", format!("repo@{hash}")),
        ("synt.mcp.env_passthrough", "DOCS_TOKEN".into()),
    ] {
        assert!(matches!(
            st.edit_list(k, &add(&v), false),
            Err(SetError::NeedsConfirmation { .. })
        ));
        st.edit_list(k, &add(&v), true).unwrap();
        st.edit_list(k, &remove(&v), false).unwrap();
    }
    // a bare name is not bound to a definition
    assert!(
        st.edit_list("enabledMcpjsonServers", &add("repo"), true)
            .is_err()
    );
    assert!(
        st.edit_list("synt.mcp.env_passthrough", &add("A B"), true)
            .is_err()
    );
    st.edit_list("disabledMcpjsonServers", &add("repo"), false)
        .unwrap();
    assert!(
        st.edit_list("disabledMcpjsonServers", &remove("repo"), false)
            .is_err()
    );

    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    // more writes guarded: no question
    st.set_server_tools("docs", &[], &s(&["save"]), false)
        .unwrap();
    for (read, write) in [(s(&["get"]), s(&["save"])), (vec![], vec![])] {
        assert!(matches!(
            st.set_server_tools("docs", &read, &write, false),
            Err(SetError::NeedsConfirmation { .. })
        ));
    }
    st.set_server_tools("docs", &s(&["get"]), &s(&["save"]), true)
        .unwrap();
    assert_eq!(
        f.read()["synt"]["mcp"]["servers"]["docs"],
        json!({"network": "full", "read_tools": ["get"], "write_tools": ["save"]})
    );
    assert_eq!(st.server_tools("docs"), (s(&["get"]), s(&["save"])));
}
