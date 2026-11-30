//! Development only (feature `shot`): `synthesis-desktop --shot out.png --view settings [--size WxH]
//! [--search TEXT] [--confirm] [--confirm-outcomes] [--scroll PX] [--tab NAME] [--opacity PCT]` draws the whole shell (title bar,
//! TUI sample) with the Settings popup over it, offscreen, on a throwaway `SYNT_HOME` (never `~/.synt`), and
//! writes a few user values so origins, reset links and the restart badge show. `--opacity` paints the window
//! over coloured stripes (the desktop behind a real window) so the translucency can be seen.
//! `--mcp typed|confirm` fills the MCP editor (a FAKE pasted value) and asks to save it.
//! `--rule TEXT` asks to add TEXT as an allow rule (its confirmation is shown).
//! `--ask hook|longword|login|env` fills that editor (a FAKE value) and asks to save it.
//! `--key masked|revealed|typed|consent` shows the provider editor with a FAKE saved key (a file of the
//! throwaway home; the computer's credential store is never touched).

use std::{path::PathBuf, sync::Arc};

use gpui::{AppContext as _, HeadlessAppContext, px, size};
use synthesis_config::secrets::{Binding, SecretText, Secrets, reference};
use synthesis_config::{Env, ProjectTrust};

use super::SettingsView;
use super::model::{Cfg, Change};
use crate::tui_view::{TuiView, layout::Hidden};

pub struct Args {
    path: PathBuf,
    w: f32,
    h: f32,
    search: String,
    confirm: bool,
    /// The Super Agent (orchestrator) switch turned on: its disclosure is open.
    confirm_outcomes: bool,
    /// Scroll the panel down by this many pixels.
    scroll: f32,
    /// The tab to open (its label, e.g. `Memory`).
    tab: Option<String>,
    /// Window opacity in percent.
    opacity: Option<u8>,
    /// The state of the key field to show.
    key: Option<String>,
    /// An allow rule whose confirmation is open.
    rule: Option<String>,
    /// The state of the MCP editor to show.
    mcp: Option<String>,
    /// The editor whose question is open.
    ask: Option<String>,
}

/// `None` unless `--view settings` is given with `--shot`.
pub fn parse(args: &[String]) -> Option<Args> {
    let val = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
    };
    if val("--view").map(String::as_str) != Some("settings") {
        return None;
    }
    let (w, h) = val("--size")
        .and_then(|s| s.split_once('x'))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .unwrap_or((1400., 900.));
    Some(Args {
        path: PathBuf::from(val("--shot")?),
        w,
        h,
        search: val("--search").cloned().unwrap_or_default(),
        confirm: args.iter().any(|a| a == "--confirm"),
        confirm_outcomes: args.iter().any(|a| a == "--confirm-outcomes"),
        scroll: val("--scroll").and_then(|s| s.parse().ok()).unwrap_or(0.),
        tab: val("--tab").cloned(),
        opacity: val("--opacity").and_then(|s| s.parse().ok()),
        key: val("--key").cloned(),
        rule: val("--rule").cloned(),
        mcp: val("--mcp").cloned(),
        ask: val("--ask").cloned(),
    })
}

type Err = Box<dyn std::error::Error + Send + Sync>;

pub fn render(a: Args) -> Result<(), Err> {
    let tmp = std::env::temp_dir().join(format!("synthesis-settings-shot-{}", std::process::id()));
    let (home, ws) = (tmp.join("home"), tmp.join("ws"));
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&ws)?;
    let (home, ws) = (std::fs::canonicalize(&home)?, std::fs::canonicalize(&ws)?);
    let env = Env::from_pairs([
        ("HOME", home.to_string_lossy().into_owned()),
        ("SYNT_HOME", home.to_string_lossy().into_owned()),
        ("OMNIROUTE_API_KEY", "x".to_string()),
    ]);
    std::fs::write(
        home.join("synt.json"),
        r#"{"$schema":"SCHEMA","model":"omniroute/m","aliases":{"sonnet":"omniroute/m"},"fallback":["other/m","omniroute/m"],"providers":{"omniroute":{"type":"openai","baseURL":"http://localhost:20128/v1","apiKey":"{env:OMNIROUTE_API_KEY}","models":["m"]},"other":{"type":"openai","baseURL":"http://localhost:1/v1","apiKey":"{env:OTHER_API_KEY}","models":["m"]}}}"#.replace("SCHEMA", synthesis_config::SCHEMA_V1),
    )?;
    std::fs::write(ws.join("AGENTS.md"), "rules")?;
    std::fs::write(
        home.join("settings.json"),
        r#"{"synt":{"pricing":{"omniroute/m":{"input_per_mtok":1.5,"output_per_mtok":6}}},"permissions":{"allow":["Bash(cargo test:*)"],"deny":["Read(./secrets/**)"]},"autoMode":{"hard_deny":["$defaults","Never push to main"]}}"#,
    )?;
    // the editors of hooks, checks, notifications, browser logins and the env have something to show
    let path = home.join("settings.json");
    let mut doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    doc["hooks"] = serde_json::json!({
        "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "bash-guard --strict", "timeout": 10}]}],
        "Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]});
    doc["env"] = serde_json::json!({"CARGO_TERM_COLOR": "always"});
    doc["synt"]["verification"] = serde_json::json!({"checks": [{"id": "test", "command": "cargo test"}, "cargo fmt --check"]});
    doc["synt"]["notify"] =
        serde_json::json!({"command": ["/usr/bin/logger", "-t", "synt"], "timeout_secs": 10});
    doc["synt"]["browser"] = serde_json::json!({
        "secrets": {"acme": {"source": "{secret:browser/acme}", "origins": ["https://app.acme.com"], "field_kind": "password"},
                    "ci": {"source": "{env:SYNT_CI_PASSWORD}", "origins": ["http://localhost:3000"]}},
        "profiles": {"acme": {"allow_domains": ["acme-cdn.com"]}},
        "approved": {"profiles": ["acme"]}});
    std::fs::write(&path, serde_json::to_string_pretty(&doc)?)?;
    std::fs::write(
        tmp.join("managed.json"),
        r#"{"permissions":{"deny":["Bash(curl:*)"]}}"#,
    )?;
    if a.key.is_some() {
        fake_saved_key(&home)?;
    }
    std::fs::write(
        ws.join(".mcp.json"),
        r#"{"mcpServers":{"repo-tools":{"command":"./scripts/mcp","args":["--root","."],"env":{"MODE":"ci"}}}}"#,
    )?;
    // two remembered trusted folders, so the Guards tab shows its list
    {
        use synthesis_session::trust;
        let other = tmp.join("other");
        std::fs::create_dir_all(&other)?;
        let policy = trust::Policy {
            home: Some(home.join("uh")),
            synt_home: home.clone(),
        };
        for d in [&ws, &std::fs::canonicalize(&other)?] {
            let fp = trust::fingerprint_root(d).map_err(|e| e.to_string())?;
            trust::add(&home, d, "folder", &fp, &policy).map_err(|e| e.to_string())?;
        }
    }
    let cfg = Cfg {
        env,
        user_home: home.clone(),
        home: home.clone(),
        cwd: ws,
        managed: tmp.join("managed.json"),
        trust: ProjectTrust::Untrusted,
    };
    let text = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text,
        Arc::new(crate::brand::Assets),
        gpui_platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::register_fonts(cx);
        crate::theme::apply(cx);
    });
    let (tab, opacity) = (a.tab.clone(), a.opacity);
    crate::theme::set_opacity(opacity.unwrap_or(100));
    let win = cx.open_window(size(px(a.w), px(a.h)), |window, cx| {
        let tui = cx.new(|_| TuiView::new(0., Hidden::default()));
        let shell = cx.new(|cx| crate::ui::Shell::around(window, cx, tui, Ok(cfg)));
        shell.update(cx, |s, cx| {
            s.go(crate::ui::View::Settings, window, cx);
            s.settings().update(cx, |v, cx| {
                v.seed(
                    &a.search,
                    (a.confirm, a.confirm_outcomes),
                    a.scroll,
                    tab.as_deref(),
                    window,
                    cx,
                );
                if let Some(o) = opacity {
                    v.apply("synt.tui.opacity", Change::Text(o.to_string()), window, cx);
                }
            });
        });
        cx.new(|_| Behind {
            shell,
            stripes: opacity.is_some(),
        })
    })?;
    cx.run_until_parked();
    if let Some(rule) = a.rule.clone() {
        win.update(&mut cx, |behind, window, cx| {
            let settings = behind.shell.read(cx).settings().clone();
            settings.update(cx, |v, cx| {
                v.apply("permissions.allow", Change::Add(rule), window, cx)
            });
        })?;
        cx.run_until_parked();
    }
    if let Some(editor) = a.ask.clone() {
        win.update(&mut cx, |behind, window, cx| {
            let settings = behind.shell.read(cx).settings().clone();
            settings.update(cx, |v, cx| v.seed_editor(&editor, window, cx));
        })?;
        cx.run_until_parked();
    }
    if let Some(state) = a.mcp.clone() {
        win.update(&mut cx, |behind, window, cx| {
            let settings = behind.shell.read(cx).settings().clone();
            settings.update(cx, |v, cx| v.seed_mcp(&state, &home, window, cx));
        })?;
        cx.run_until_parked();
    }
    // no frame loop here: what waits for the next frame (a question's scroll box) runs now
    win.update(&mut cx, |_, window, cx| {
        window.simulate_next_frame(cx);
    })?;
    cx.run_until_parked();
    if let Some(key) = a.key.as_deref() {
        win.update(&mut cx, |behind, window, cx| {
            let settings = behind.shell.read(cx).settings().clone();
            settings.update(cx, |v, cx| v.seed_key(key, &home, window, cx));
        })?;
        cx.run_until_parked();
        // the saved key is read on a background thread: press the eye after the form is drawn
        if key == "revealed" {
            win.update(&mut cx, |behind, _, cx| {
                let settings = behind.shell.read(cx).settings().clone();
                settings.update(cx, |v, cx| v.reveal_for_shot(cx));
            })?;
            cx.run_until_parked();
        }
        // the form sits under the built-in cards: scroll to it, then draw again
        win.update(&mut cx, |behind, _, cx| {
            let settings = behind.shell.read(cx).settings().clone();
            settings.update(cx, |v, cx| {
                v.scroll.set_offset(gpui::point(px(0.), px(-a.scroll)));
                cx.notify();
            });
        })?;
        cx.run_until_parked();
    }
    let img = cx.capture_screenshot(win.into())?;
    img.save(&a.path)?;
    drop(cx);
    let _ = std::fs::remove_dir_all(&tmp);
    eprintln!(
        "wrote {} ({}x{})",
        a.path.display(),
        img.width(),
        img.height()
    );
    Ok(())
}

/// A provider with a made-up key in the fallback file of the throwaway home.
fn fake_saved_key(home: &std::path::Path) -> Result<(), Err> {
    let name = "provider/acme/apiKey";
    Secrets::with_store(home, std::result::Result::Err("shot".into()))
        .set(
            name,
            &SecretText::new("sk-fake-shot-key-not-real-0000000000WXYZ"),
            &Binding::provider("acme", "https://llm.example.com/v1", "anthropic"),
            true,
        )
        .map_err(|e| e.to_string())?;
    std::fs::write(
        home.join("synt.json"),
        serde_json::json!({"$schema": synthesis_config::SCHEMA_V1, "providers": {"acme": {
            "type": "anthropic", "baseURL": "https://llm.example.com/v1",
            "apiKey": reference(name), "models": ["m"]}}})
        .to_string(),
    )?;
    Ok(())
}

/// The shell, over coloured stripes when the opacity is being looked at.
struct Behind {
    shell: gpui::Entity<crate::ui::Shell>,
    stripes: bool,
}

impl gpui::Render for Behind {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement as _, Styled as _, div};
        let mut d = div().relative().size_full().flex();
        if self.stripes {
            for c in [0xd94a4a, 0xe8c547, 0x3fa7d6, 0x59c47a, 0xb06ad9] {
                d = d.child(div().h_full().flex_1().bg(gpui::rgb(c)));
            }
        }
        d.child(div().absolute().inset_0().child(self.shell.clone()))
    }
}

impl SettingsView {
    /// Opens the fake provider in the editor in the wanted state.
    fn seed_key(
        &mut self,
        state: &str,
        home: &std::path::Path,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(m) = &mut self.model {
            m.use_secrets(Secrets::with_store(home, Err("no session bus".into())));
        }
        match state {
            "typed" | "consent" => {
                self.prov_clear(window, cx);
                for (i, text) in ["gateway", "https://gw.example.com"].iter().enumerate() {
                    self.prov_in[i].update(cx, |s, cx| s.set_value(*text, window, cx));
                }
                self.keys
                    .input(super::keys::Slot::Custom)
                    .update(cx, |s, cx| {
                        s.set_value("sk-fake-typed-key-not-real", window, cx)
                    });
                if state == "consent" {
                    self.prov_save(window, cx);
                }
            }
            _ => self.prov_edit("acme", window, cx),
        }
    }

    /// Fills the MCP editor with a server and a made-up value; `confirm` asks to save it.
    fn seed_mcp(
        &mut self,
        state: &str,
        home: &std::path::Path,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(m) = &mut self.model {
            m.use_secrets(Secrets::with_store(home, Err("shot".into())));
        }
        for (input, text) in [
            (&self.mcp.name, "tracker"),
            (&self.mcp.command, "npx"),
            (&self.mcp.key, "TRACKER_TOKEN"),
            (&self.mcp.value, "fake-shot-token-not-real"),
        ] {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        self.mcp.args.update(cx, |s, cx| {
            s.set_value("-y\n@scope/tracker-server", window, cx)
        });
        if state == "confirm" {
            self.mcp_ask_save(window, cx);
        }
    }

    /// Fills an editor and opens its question; nothing is saved.
    fn seed_editor(
        &mut self,
        which: &str,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let e = &self.editors;
        let (hook, env_name, env_value) =
            (e.command.clone(), e.env_name.clone(), e.env_value.clone());
        let b = &e.browser;
        let (name, origins, value) = (b.name.clone(), b.origins.clone(), b.value.clone());
        match which {
            "hook" => {
                let long = format!(
                    "/usr/local/bin/audit-hook --log /var/log/synt/audit.log {}",
                    "--redact token ".repeat(30)
                );
                hook.update(cx, |s, cx| s.set_value(long, window, cx));
                self.hook_save(window, cx);
            }
            "longword" => {
                let long = format!("/usr/local/bin/{}", "abcdefgh".repeat(500));
                hook.update(cx, |s, cx| s.set_value(long, window, cx));
                self.hook_save(window, cx);
            }
            "login" => {
                name.update(cx, |s, cx| s.set_value("shop", window, cx));
                origins.update(cx, |s, cx| {
                    s.set_value("https://shop.example.com", window, cx)
                });
                value.update(cx, |s, cx| {
                    s.set_value("fake-shot-login-value-not-real", window, cx)
                });
                self.login_save(window, cx);
            }
            _ => {
                env_name.update(cx, |s, cx| s.set_value("RUST_LOG", window, cx));
                env_value.update(cx, |s, cx| s.set_value("info", window, cx));
                self.env_save(window, cx);
            }
        }
    }

    fn reveal_for_shot(&mut self, cx: &mut gpui::Context<Self>) {
        let saved = self.keys.saved.clone();
        self.toggle_reveal(super::keys::Slot::Custom, saved, cx);
    }

    /// Shot setup: a few user values, a server, a search text, an open confirmation.
    fn seed(
        &mut self,
        search: &str,
        confirm: (bool, bool),
        scroll: f32,
        tab: Option<&str>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if search.is_empty() {
            for (k, c) in [
                ("synt.memory.enabled", Change::Bool(false)),
                ("synt.budget.max_turns", Change::Text("40".into())),
                ("synt.tui.panels.usage", Change::Bool(false)),
                ("synt.mcp.toolSearch", Change::Choice("on".into())),
            ] {
                self.apply(k, c, window, cx);
            }
            self.apply(
                "synt.images.retentionDays",
                Change::Text("9999".into()),
                window,
                cx,
            );
            if let Some(m) = &mut self.model
                && let Ok((home, secrets)) = m.mcp_target()
            {
                // no value is saved here: the computer's credential store is never touched
                let docs = synthesis_app::mcp_cfg::Form {
                    name: "docs".into(),
                    transport: "http".into(),
                    url: "https://example.com/mcp".into(),
                    headers: "Authorization: Bearer ${DOCS_TOKEN}".into(),
                    ..Default::default()
                };
                let _ = synthesis_app::mcp_cfg::save(&home, &secrets, &docs, &[], None, false);
                m.mcp_saved();
            }
        } else {
            self.search
                .update(cx, |s, cx| s.set_value(search.to_string(), window, cx));
            if let Some(m) = &mut self.model {
                m.filter = search.into();
            }
        }
        if let Some(t) = tab.and_then(|t| super::NAV.into_iter().find(|n| n.label() == t)) {
            self.tab = t;
        }
        self.scroll.set_offset(gpui::point(px(0.), px(-scroll)));
        if confirm.0 {
            self.apply("synt.memory.reflection", Change::Bool(true), window, cx);
        }
        if confirm.1 {
            self.apply("synt.orchestrator.enabled", Change::Bool(true), window, cx);
        }
    }
}
