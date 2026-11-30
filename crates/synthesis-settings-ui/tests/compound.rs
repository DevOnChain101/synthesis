//! Hooks, required checks, notifications and the program settings.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use synthesis_config::{Env, LoadContext, ProjectTrust};
use synthesis_settings_ui::{
    CheckForm, Compound, HookAt, HookForm, NotifyForm, SetError, SettingsStore,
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
