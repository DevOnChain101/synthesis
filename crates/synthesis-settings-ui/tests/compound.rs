//! Hooks, required checks, notifications and the program settings.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use synthesis_config::{Env, LoadContext, ProjectTrust};
use synthesis_settings_ui::{
    Approval, CheckForm, Compound, HookAt, HookForm, ListEdit, LoginForm, NotifyForm, SetError,
    SettingsStore,
};

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for d in ["home", "proj/.synt", "proj/scripts", "bin"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["proj/hook.py", "proj/scripts/x.sh", "bin/tool"] {
            fs::write(root.join(f), "x").unwrap();
        }
        Fx { _dir: dir, root }
    }
    fn user(&self) -> PathBuf {
        self.root.join("home/settings.json")
    }
    fn path(&self, p: &str) -> String {
        self.root.join(p).to_str().unwrap().into()
    }
    fn open(&self) -> SettingsStore {
        let env = Env::default();
        let (cwd, home) = (self.root.join("proj"), self.root.join("home"));
        let ctx = LoadContext {
            cwd: &cwd,
            synthesis_home: &home,
            user_home: &home,
            env: &env,
        };
        SettingsStore::open(
            &ctx,
            ProjectTrust::Untrusted,
            &self.root.join("m.json"),
            None,
        )
    }
    fn read(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.user()).unwrap()).unwrap()
    }
    fn write(&self, p: &Path, v: Value) {
        fs::write(p, v.to_string()).unwrap();
    }
}

fn form(command: &str) -> HookForm {
    HookForm {
        event: "PreToolUse".into(),
        matcher: "Bash".into(),
        command: command.into(),
        ..Default::default()
    }
}

#[test]
fn a_hook_is_asked_about_exactly_and_edits_keep_unknown_keys() {
    let fx = Fx::new();
    fx.write(
        &fx.user(),
        json!({"keep": 1, "hooks": {"PreToolUse": [{"matcher": "Bash", "extra": true,
            "hooks": [{"type": "command", "command": "old-guard", "source": "me"}]}]}}),
    );
    let mut s = fx.open();
    let at = HookAt {
        event: "PreToolUse".into(),
        group: fx.read()["hooks"]["PreToolUse"][0].clone(),
        hook: fx.read()["hooks"]["PreToolUse"][0]["hooks"][0].clone(),
    };
    let c = Compound::Hook {
        old: Some(at.clone()),
        new: Some(HookForm {
            timeout: "5".into(),
            fail_open: true,
            ..form("new-guard --strict")
        }),
    };
    let before = fs::read_to_string(fx.user()).unwrap();
    let q = s.question(&c).unwrap();
    assert!(
        q.confirm && q.detail.contains("command:\nnew-guard --strict"),
        "{}",
        q.detail
    );
    assert!(q.detail.contains("fail open") && q.detail.contains("timeout: 5 s"));
    assert!(matches!(
        s.commit(&c, false),
        Err(SetError::NeedsConfirmation { .. })
    ));
    assert_eq!(fs::read_to_string(fx.user()).unwrap(), before);
    s.commit(&c, true).unwrap();
    let v = fx.read();
    let group = &v["hooks"]["PreToolUse"][0];
    assert_eq!(v["keep"], 1);
    assert_eq!(group["extra"], true);
    assert_eq!(
        group["hooks"][0],
        json!({"type": "command", "command": "new-guard --strict", "source": "me", "timeout": 5, "fail_open": true})
    );
    // the entry shown before is gone: nothing is written over what changed
    let stale = Compound::Hook {
        old: Some(at),
        new: None,
    };
    assert!(matches!(
        s.commit(&stale, true),
        Err(SetError::Invalid { .. })
    ));
    // removing asks too, and the last hook removes the section
    let at = HookAt {
        event: "PreToolUse".into(),
        group: group.clone(),
        hook: group["hooks"][0].clone(),
    };
    let rm = Compound::Hook {
        old: Some(at),
        new: None,
    };
    assert!(s.question(&rm).unwrap().confirm);
    s.commit(&rm, true).unwrap();
    assert_eq!(fx.read(), json!({"keep": 1}));
}

#[test]
fn a_hook_never_names_project_files_hidden_text_or_a_token() {
    let fx = Fx::new();
    let mut s = fx.open();
    let inside = fx.path("proj/hook.py");
    let through = format!("python3 {inside}");
    for bad in [
        "./hook.sh",
        "python3 hook.py",
        "bash scripts/x.sh",
        "echo ok && ../x",
        "$CLAUDE_PROJECT_DIR/guard",
        "sh -c \"$PWD/x\"",
        "cat < hook.py",
        &inside,
        &through,
        "echo a\nrm -rf /",
        "echo \u{202e}abc",
        "curl -H sk-abcdefgh12345678 x",
        "",
    ] {
        let c = Compound::Hook {
            old: None,
            new: Some(form(bad)),
        };
        assert!(
            matches!(s.commit(&c, true), Err(SetError::Invalid { .. })),
            "{bad:?}"
        );
    }
    assert!(!fx.user().exists());
    let outside = format!("{} --url https://example.com/a/b", fx.path("bin/tool"));
    for good in ["git status", "jq -r .tool_name", &outside] {
        let c = Compound::Hook {
            old: None,
            new: Some(form(good)),
        };
        s.commit(&c, true).unwrap_or_else(|e| panic!("{good}: {e}"));
    }
    let mut bad = form("true");
    bad.matcher = "(".into();
    assert!(
        s.commit(
            &Compound::Hook {
                old: None,
                new: Some(bad)
            },
            true
        )
        .is_err()
    );
}

#[test]
fn required_checks_keep_their_unknown_keys_and_the_managed_file_locks_them() {
    let fx = Fx::new();
    fx.write(
        &fx.user(),
        json!({"synt": {"verification": {"checks": ["make lint", {"command": "make test", "note": 1}]}}}),
    );
    let mut s = fx.open();
    let old = json!({"command": "make test", "note": 1});
    let c = Compound::Check {
        old: Some(old),
        new: Some(CheckForm {
            id: "unit".into(),
            text: String::new(),
            command: "make unit".into(),
        }),
    };
    assert!(s.question(&c).unwrap().detail.contains("make unit"));
    assert!(s.commit(&c, false).is_err());
    s.commit(&c, true).unwrap();
    assert_eq!(
        fx.read()["synt"]["verification"]["checks"],
        json!(["make lint", {"command": "make unit", "note": 1, "id": "unit"}])
    );
    s.commit(
        &Compound::Check {
            old: Some(json!("make lint")),
            new: None,
        },
        true,
    )
    .unwrap();
    assert_eq!(
        fx.read()["synt"]["verification"]["checks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    fx.write(
        &fx.root.join("m.json"),
        json!({"synt": {"verification": {"checks": []}}}),
    );
    assert!(matches!(s.commit(&c, true), Err(SetError::Locked { .. })));
}

#[test]
fn notifications_are_saved_whole_shown_by_argument_and_refuse_project_programs() {
    let fx = Fx::new();
    fx.write(&fx.user(), json!({"synt": {"notify": {"later": 1}}}));
    let mut s = fx.open();
    let tool = fx.path("bin/tool");
    let form = |command: String| NotifyForm {
        kind: "command".into(),
        command,
        timeout: "20".into(),
        network: true,
        include_text: false,
    };
    for bad in [
        fx.path("proj/hook.py"),
        format!("{tool}\n{}", fx.path("proj/hook.py")),
        "./notify".into(),
        String::new(),
    ] {
        let c = Compound::Notify(Some(form(bad.clone())));
        assert!(s.commit(&c, true).is_err(), "{bad:?}");
    }
    let c = Compound::Notify(Some(form(format!("{tool}\n--to\nme and you"))));
    let q = s.question(&c).unwrap();
    assert!(
        q.detail.contains("argument: \"me and you\""),
        "{}",
        q.detail
    );
    assert!(s.commit(&c, false).is_err());
    s.commit(&c, true).unwrap();
    let n = &fx.read()["synt"]["notify"];
    assert_eq!(n["later"], 1);
    assert_eq!(n["command"], json!([tool, "--to", "me and you"]));
    assert_eq!(
        (n["timeout_secs"].as_u64(), n["network"].as_bool()),
        (Some(20), Some(true))
    );
    // turning off narrows: no question
    s.commit(&Compound::Notify(None), false).unwrap();
    assert_eq!(fx.read()["synt"].get("notify"), None);
}

#[test]
fn a_program_setting_is_confirmed_and_lies_outside_the_workspace() {
    let fx = Fx::new();
    let mut s = fx.open();
    let key = "synt.worktree.gitPath";
    let inside = json!(fx.path("proj/hook.py"));
    assert!(matches!(
        s.set_confirmed(key, inside),
        Err(SetError::Invalid { .. })
    ));
    assert!(s.set_confirmed(key, json!("git")).is_err());
    let ok = json!(fx.path("bin/tool"));
    assert!(matches!(
        s.set(key, ok.clone()),
        Err(SetError::NeedsConfirmation { .. })
    ));
    s.set_confirmed(key, ok.clone()).unwrap();
    assert_eq!(fx.read()["synt"]["worktree"]["gitPath"], ok);
    // the editors' keys are not written as one value, nor removed whole
    assert!(s.set_confirmed("hooks", json!({})).is_err());
    assert!(s.unset_confirmed("hooks").is_err());
}

#[test]
fn a_browser_login_is_a_reference_bound_to_its_origins() {
    let fx = Fx::new();
    let mut s = fx.open();
    let form = |origins: &str| LoginForm {
        name: "acme".into(),
        origins: origins.into(),
        field: "password".into(),
        reference: String::new(),
    };
    let add = Compound::Login {
        old: None,
        new: Some(form("https://App.acme.com:443/")),
        pasted: true,
    };
    let (name, bind) = add.saved_binding().unwrap();
    assert_eq!(name, "browser/acme");
    assert_eq!(bind.base_url, "https://app.acme.com password");
    let q = s.question(&add).unwrap();
    assert!(
        q.detail
            .contains("may be typed into: https://app.acme.com\n"),
        "{}",
        q.detail
    );
    assert!(s.commit(&add, false).is_err());
    s.commit(&add, true).unwrap();
    let entry = fx.read()["synt"]["browser"]["secrets"]["acme"].clone();
    assert_eq!(
        entry,
        json!({"source": "{secret:browser/acme}", "origins": ["https://app.acme.com"], "field_kind": "password"})
    );
    // approvals: only for a bound origin
    let approve = |origin: &str, add| Compound::Approve {
        what: Approval::Secret {
            secret: "acme".into(),
            origin: origin.into(),
        },
        add,
    };
    assert!(s.commit(&approve("https://evil.com", true), true).is_err());
    assert!(
        s.commit(&approve("https://app.acme.com", true), false)
            .is_err()
    );
    s.commit(&approve("https://app.acme.com", true), true)
        .unwrap();
    let edit = |new, pasted| Compound::Login {
        old: Some(("acme".into(), entry.clone())),
        new: Some(new),
        pasted,
    };
    // another address needs the value again; a reference never names a project file or another key
    assert!(
        s.commit(&edit(form("https://evil.com"), false), true)
            .is_err()
    );
    for bad in [
        format!("{{file:{}}}", fx.path("proj/hook.py")),
        "{secret:provider/openai/apiKey}".into(),
        "hunter2".into(),
        "{env:HOME}".into(),
    ] {
        let mut f = form("https://app.acme.com");
        f.reference = bad.clone();
        assert!(s.commit(&edit(f, false), true).is_err(), "{bad}");
    }
    for bad in ["http://app.acme.com", "https://a.com/login", ""] {
        assert!(s.commit(&edit(form(bad), true), true).is_err(), "{bad:?}");
    }
    // same address: kept without pasting, and the approval stays
    s.commit(&edit(form("https://app.acme.com"), false), true)
        .unwrap();
    assert_eq!(
        fx.read()["synt"]["browser"]["approved"]["secrets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // a pasted value for another address drops the approval of the old one
    s.commit(&edit(form("https://other.acme.com"), true), true)
        .unwrap();
    let now = fx.read()["synt"]["browser"]["secrets"]["acme"].clone();
    assert_eq!(
        fx.read()["synt"]["browser"]["approved"]["secrets"],
        json!([])
    );
    s.commit(
        &Compound::Login {
            old: Some(("acme".into(), now)),
            new: None,
            pasted: false,
        },
        true,
    )
    .unwrap();
    assert_eq!(
        fx.read()["synt"]["browser"]
            .get("secrets")
            .and_then(|v| v.get("acme")),
        None
    );
}

#[test]
fn profiles_take_domains_only_and_keep_what_they_hold() {
    let fx = Fx::new();
    fx.write(
        &fx.user(),
        json!({"synt": {"browser": {"profiles": {"acme": {"note": 1, "allow_domains": []}}, "later": true}}}),
    );
    let mut s = fx.open();
    let old = Some(json!({"note": 1, "allow_domains": []}));
    let set = |domains: &str| Compound::Profile {
        name: "acme".into(),
        old: old.clone(),
        domains: Some(domains.into()),
    };
    for bad in ["com", "co.uk", "https://a.com", "*.a.com", "a.com/x", ""] {
        assert!(s.commit(&set(bad), true).is_err(), "{bad:?}");
    }
    assert!(s.commit(&set("cdn.acme.com"), false).is_err());
    s.commit(&set("CDN.acme.com\nlocalhost"), true).unwrap();
    let v = fx.read();
    assert_eq!(v["synt"]["browser"]["later"], true);
    assert_eq!(
        v["synt"]["browser"]["profiles"]["acme"],
        json!({"note": 1, "allow_domains": ["cdn.acme.com", "localhost"]})
    );
    let approve = Compound::Approve {
        what: Approval::Profile("acme".into()),
        add: true,
    };
    assert!(s.commit(&approve, false).is_err());
    s.commit(&approve, true).unwrap();
    // taking it back narrows: no question
    let take = Compound::Approve {
        what: Approval::Profile("acme".into()),
        add: false,
    };
    s.commit(&take, false).unwrap();
    assert_eq!(
        fx.read()["synt"]["browser"]["approved"]["profiles"],
        json!([])
    );
}

#[test]
fn env_variables_are_shown_as_written_and_never_secret_or_pointing_into_the_project() {
    let fx = Fx::new();
    fx.write(&fx.user(), json!({"env": {"KEEP": 1, "FOO": "old"}}));
    let mut s = fx.open();
    let set = |name: &str, old: Option<Value>, new: &str| Compound::Env {
        name: name.into(),
        old,
        new: Some(new.into()),
    };
    let inside = fx.path("proj/hook.py");
    let bad_path = std::env::join_paths([fx.path("bin"), fx.path("proj")]).unwrap();
    let require = format!("--require={inside}");
    for (name, v) in [
        ("MY_API_KEY", "x"),
        ("SYNT_HOME", "x"),
        ("1BAD", "x"),
        ("A", "line\nbreak"),
        ("A", "ghp_abcdefgh12345678"),
        ("PATH", "bin"),
        ("PATH", bad_path.to_str().unwrap()),
        ("BASH_ENV", inside.as_str()),
        ("BASH_ENV", "./rc"),
        ("NODE_OPTIONS", require.as_str()),
    ] {
        assert!(s.commit(&set(name, None, v), true).is_err(), "{name}={v}");
    }
    let c = set("FOO", Some(json!("old")), "two  words ");
    let q = s.question(&c).unwrap();
    assert!(q.detail.ends_with("FOO=\"two  words \""), "{}", q.detail);
    assert!(s.commit(&c, false).is_err());
    s.commit(&c, true).unwrap();
    // a variable that is already set is edited, never silently replaced
    assert!(s.commit(&set("FOO", None, "x"), true).is_err());
    s.commit(&set("PATH", None, &fx.path("bin")), true).unwrap();
    assert_eq!(fx.read()["env"]["KEEP"], 1);
    assert_eq!(fx.read()["env"]["FOO"], "two  words ");
    fx.write(&fx.root.join("m.json"), json!({"env": {"FOO": "managed"}}));
    let c = set("FOO", Some(json!("two  words ")), "x");
    assert!(matches!(s.commit(&c, true), Err(SetError::Locked { .. })));
}

#[test]
fn the_remaining_keys_are_written_as_their_loaders_read_them() {
    let fx = Fx::new();
    let mut s = fx.open();
    for (key, value) in [
        ("synt.orchestrator.max_parallel_workers", json!(4)),
        ("synt.orchestrator.attempt.max_wall_secs", json!(60)),
        ("synt.orchestrator.planner.mode", json!("model")),
        ("synt.orchestrator.planner.model", json!("acme/big")),
        ("synt.conductor.confirm", json!({"auto": ["interrupt"]})),
        ("synt.conductor.model", json!("acme/big")),
        ("synt.peers.enabled", json!(true)),
        ("synt.peers.max_cost_usd", json!(0.5)),
    ] {
        s.set_confirmed(key, value.clone())
            .or_else(|_| s.set(key, value))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(s.diagnostics.is_empty(), "{key}: {:?}", s.diagnostics);
    }
    for (key, bad) in [
        ("synt.conductor.confirm", json!({"auto": ["close"]})),
        ("synt.conductor.confirm", json!({"auto": []})),
        ("synt.conductor.model", json!("big")),
        ("synt.orchestrator.planner.model", json!("a b")),
        ("synt.orchestrator.planner.max_cost_usd", json!(11)),
    ] {
        assert!(s.set_confirmed(key, bad.clone()).is_err(), "{key} {bad}");
    }
    let add = ListEdit::Add("git log\u{202e}".into());
    assert!(
        s.edit_list("synt.peers.share_commands", &add, true)
            .is_err()
    );
    let hidden = ListEdit::Add("sess:a\u{200b}b".into());
    assert!(s.edit_list("synt.peers.allow", &hidden, true).is_err());
    let add = ListEdit::Add("git status".into());
    let k = "synt.peers.share_commands";
    assert!(s.edit_list(k, &add, false).is_err());
    s.edit_list(k, &add, true).unwrap();
    // a reset can widen what peers may do: it asks
    assert!(matches!(
        s.unset("synt.peers.allow"),
        Err(SetError::NeedsConfirmation { .. })
    ));
    assert_eq!(
        fx.read()["synt"]["peers"]["share_commands"],
        json!(["git status"])
    );
}

#[test]
fn relative_words_and_code_loading_variables_are_refused() {
    let fx = Fx::new();
    let mut s = fx.open();
    for bad in [
        "not-there/run",
        "tool --config etc/x.toml",
        "FOO=bin/x git status",
        "sh -c 'sub/x'",
        "make -C .",
        "cat < a/b",
    ] {
        let c = Compound::Hook {
            old: None,
            new: Some(form(bad)),
        };
        assert!(s.commit(&c, true).is_err(), "{bad:?}");
    }
    let tool = fx.path("bin/tool");
    for bad in [format!("{tool}\n--out=rel/file"), format!("{tool}\n..")] {
        let c = Compound::Notify(Some(NotifyForm {
            kind: "command".into(),
            command: bad.clone(),
            timeout: String::new(),
            network: false,
            include_text: false,
        }));
        assert!(s.commit(&c, true).is_err(), "{bad:?}");
    }
    let env = |name: &str, v: &str| Compound::Env {
        name: name.into(),
        old: None,
        new: Some(v.into()),
    };
    let bin = fx.path("bin");
    let join = |a: &str, b: &str| {
        std::env::join_paths([a, b])
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let (empty_end, dot) = (join(&bin, ""), join(&bin, "."));
    let mut bad: Vec<(&str, &str)> = vec![
        ("FOO", "."),
        ("FOO", ".."),
        ("FOO", &empty_end),
        ("FOO", &dot),
        ("FOO", "rel/dir"),
        ("NODE_OPTIONS", "--require=x/y.js"),
    ];
    for name in [
        "BASH_ENV",
        "ENV",
        "ZDOTDIR",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "NODE_PATH",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "PERL5LIB",
        "RUBYLIB",
        "GIT_CONFIG_GLOBAL",
    ] {
        for v in ["", "rc", "evil.so", &empty_end] {
            bad.push((name, v));
        }
    }
    let preload = format!("{} evil.so", fx.path("bin/tool"));
    bad.push(("LD_PRELOAD", &preload));
    let inside = fx.path("proj");
    bad.push(("PYTHONPATH", &inside));
    for (name, v) in bad {
        assert!(s.commit(&env(name, v), true).is_err(), "{name}={v:?}");
    }
    assert!(!fx.user().exists());
    for (name, v) in [
        ("PYTHONPATH", bin.as_str()),
        ("HOMEPAGE", "https://a.com/x"),
    ] {
        s.commit(&env(name, v), true)
            .unwrap_or_else(|e| panic!("{name}={v}: {e}"));
    }
}

#[test]
fn super_agent_limits_and_their_resets_ask_and_a_bad_value_is_never_asked_about() {
    let fx = Fx::new();
    let mut s = fx.open();
    for key in [
        "synt.orchestrator.max_parallel_workers",
        "synt.orchestrator.max_turns",
        "synt.orchestrator.attempt.max_cost_usd",
        "synt.conductor.max_sessions",
        "synt.conductor.max_cost_usd",
    ] {
        assert!(
            matches!(
                s.set(key, json!(2)),
                Err(SetError::NeedsConfirmation { .. })
            ),
            "{key}"
        );
        assert!(
            matches!(s.unset(key), Err(SetError::NeedsConfirmation { .. })),
            "{key}"
        );
    }
    for (key, bad) in [
        ("synt.conductor.model", json!("a/b\u{202e}")),
        ("synt.orchestrator.planner.model", json!("a b")),
        ("synt.worktree.gitPath", json!("git\u{200b}")),
        ("synt.orchestrator.max_turns", json!(100000)),
    ] {
        assert!(
            matches!(s.set(key, bad), Err(SetError::Invalid { .. })),
            "{key}"
        );
    }
}

#[test]
fn approvals_leave_when_the_field_widens_and_the_question_says_what_is_pre_approved() {
    let fx = Fx::new();
    let entry = json!({"source": "{env:SYNT_A_PASSWORD}", "origins": ["https://a.com"], "field_kind": "password"});
    fx.write(
        &fx.user(),
        json!({"synt": {"browser": {"secrets": {"a": entry},
            "approved": {"profiles": ["p"], "secrets": [{"secret": "a", "origin": "https://a.com"}]}}}}),
    );
    let mut s = fx.open();
    let edit = |field: &str| Compound::Login {
        old: Some(("a".into(), entry.clone())),
        new: Some(LoginForm {
            name: "a".into(),
            origins: "https://a.com".into(),
            field: field.into(),
            reference: String::new(),
        }),
        pasted: false,
    };
    let kept = s.question(&edit("password")).unwrap().detail;
    assert!(kept.contains("stays pre-approved"), "{kept}");
    for widened in ["", "username"] {
        let d = s.question(&edit(widened)).unwrap().detail;
        assert!(d.contains("pre-approval removed: https://a.com"), "{d}");
    }
    s.commit(&edit(""), true).unwrap();
    assert_eq!(
        fx.read()["synt"]["browser"]["approved"]["secrets"],
        json!([])
    );
    let profile = Compound::Profile {
        name: "p".into(),
        old: None,
        domains: Some("a.com".into()),
    };
    assert!(
        s.question(&profile)
            .unwrap()
            .detail
            .contains("pre-approved")
    );
}
