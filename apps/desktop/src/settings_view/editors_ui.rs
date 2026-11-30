//! The editors of settings that are not one value (docs/specs/settings-ui.md 4.6, 4.7): hooks,
//! required checks and notifications (the browser's are in `browser_ui`). `synthesis_settings_ui` checks and writes; this file holds
//! the inputs and paints. A change that runs something is written only after the dialog that shows
//! it was read to its end.

use gpui::{
    AnyElement, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use serde_json::Value;
use synthesis_cli_ui_render::theme as t;
use synthesis_harness::sanitize_for_display as san;
use synthesis_settings_ui::{
    CheckForm, Compound, HOOK_EVENTS, HookAt, HookForm, NotifyForm, Origin,
};

use super::browser_ui::BrowserEditors;
use super::model::{Model, Outcome, origin_label};
use super::{SettingsView, btn, ring, small, switch};

pub(super) fn line(
    ph: &'static str,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(ph))
}

pub(super) fn area(
    ph: &'static str,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Entity<TextareaState> {
    cx.new(|cx| {
        TextareaState::new(window, cx)
            .placeholder(ph)
            .auto_grow(2, 6)
    })
}

pub(super) fn set_line(
    i: &Entity<InputState>,
    v: &str,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) {
    let v = v.to_string();
    i.update(cx, |s, cx| s.set_value(v, window, cx));
}

pub(super) fn set_area(
    i: &Entity<TextareaState>,
    v: &str,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) {
    let v = v.to_string();
    i.update(cx, |s, cx| s.set_value(v, window, cx));
}

/// A button that is also reachable with the keyboard and by tests (`debug_selector` = its id).
pub(super) fn button(
    id: impl Into<String>,
    label: &str,
    primary: bool,
) -> gpui::Stateful<gpui::Div> {
    let id: String = id.into();
    btn(id.clone(), label, primary)
        .debug_selector(move || id.clone())
        .tab_index(0)
        .focus_visible(ring)
}

pub(super) fn label(text: &str) -> AnyElement {
    small(text.to_string(), t::MUTED)
        .mt(px(6.))
        .into_any_element()
}

pub(super) fn note(text: impl Into<String>, c: t::Rgb) -> AnyElement {
    small(text.into(), c).into_any_element()
}

/// Where the rows of `keys` would be: their editor.
pub(super) fn anchor(keys: &[&str]) -> AnyElement {
    let mut d = div();
    for k in keys {
        let sel = format!("row-{k}");
        d = d.child(div().debug_selector(move || sel.clone()).h(px(1.)));
    }
    d.into_any_element()
}

/// A row of choices; the chosen one is marked.
pub(super) fn choices(
    id: &str,
    all: &[&'static str],
    on: impl Fn(&str) -> bool,
    pick: impl Fn(&mut SettingsView, &'static str, &mut Window, &mut Context<SettingsView>)
    + Clone
    + 'static,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let mut row = div().flex().flex_wrap().gap(px(4.));
    for (i, name) in all.iter().copied().enumerate() {
        let pick = pick.clone();
        row = row.child(
            button(format!("{id}-{i}"), name, on(name)).on_click(cx.listener(
                move |this, _: &ClickEvent, w, cx| {
                    pick(this, name, w, cx);
                    cx.notify();
                },
            )),
        );
    }
    row.into_any_element()
}

/// A switch with its words.
pub(super) fn toggle(
    id: &'static str,
    text: &str,
    on: bool,
    flip: impl Fn(&mut SettingsView) + 'static,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .tab_index(0)
                .focus_visible(ring)
                .rounded(px(10.))
                .cursor_pointer()
                .child(switch(on, false))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    flip(this);
                    cx.notify();
                })),
        )
        .child(small(text.to_string(), t::TEXT).flex_1().min_w(px(0.)))
        .into_any_element()
}

/// One entry of a list: its lines, where it comes from and its buttons.
pub(super) fn entry_row(
    lines: Vec<String>,
    origin: Option<&str>,
    buttons: Vec<gpui::Stateful<gpui::Div>>,
) -> AnyElement {
    let mut text = div().flex().flex_col().flex_1().min_w(px(0.));
    for (i, l) in lines.into_iter().enumerate() {
        text = text.child(small(l, if i == 0 { t::TEXT_STRONG } else { t::MUTED }));
    }
    if let Some(o) = origin {
        text = text.child(small(format!("from {o}: not edited here"), t::MUTED));
    }
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .py(px(3.))
        .child(text)
        .children(buttons)
        .into_any_element()
}

pub(super) struct Editors {
    pub event: &'static str,
    pub matcher: Entity<InputState>,
    pub command: Entity<InputState>,
    pub condition: Entity<InputState>,
    pub timeout: Entity<InputState>,
    pub fail_open: bool,
    /// The hook being edited, as it was read.
    pub hook: Option<HookAt>,
    pub check_id: Entity<InputState>,
    pub check_text: Entity<InputState>,
    pub check_command: Entity<InputState>,
    pub check: Option<Value>,
    pub notify_kind: &'static str,
    pub notify_command: Entity<TextareaState>,
    pub notify_timeout: Entity<InputState>,
    pub network: bool,
    pub include_text: bool,
    pub env_name: Entity<InputState>,
    pub env_value: Entity<InputState>,
    /// The variable being edited, as it was read.
    pub env: Option<(String, Value)>,
    pub browser: BrowserEditors,
}

impl Editors {
    pub fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Editors {
            event: HOOK_EVENTS[0],
            matcher: line("tool names or a regex; empty: every call", window, cx),
            command: line("/usr/local/bin/my-hook", window, cx),
            condition: line("optional, for example Bash(git *)", window, cx),
            timeout: line("seconds; empty: default", window, cx),
            fail_open: false,
            hook: None,
            check_id: line("optional name", window, cx),
            check_text: line("optional description", window, cx),
            check_command: line("cargo test", window, cx),
            check: None,
            notify_kind: "command",
            notify_command: area("one argument per line, the program first", window, cx),
            notify_timeout: line("10", window, cx),
            network: false,
            include_text: false,
            env_name: line("NAME", window, cx),
            env_value: line("value", window, cx),
            env: None,
            browser: BrowserEditors::new(window, cx),
        }
    }
}

impl SettingsView {
    /// The editors show what the user file holds (opening a section, a file changed).
    pub(super) fn editors_seed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = &self.model else { return };
        let n = m
            .store
            .layers(&["synt", "notify"])
            .into_iter()
            .find(|(o, _)| *o == Origin::User)
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let argv: Vec<&str> = n["command"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        self.editors.notify_kind = if n["kind"] == "desktop" {
            "desktop"
        } else {
            "command"
        };
        self.editors.network = n["network"] == true;
        self.editors.include_text = n["include_text"] == true;
        let timeout = n["timeout_secs"]
            .as_u64()
            .map(|t| t.to_string())
            .unwrap_or_default();
        set_area(&self.editors.notify_command, &argv.join("\n"), window, cx);
        set_line(&self.editors.notify_timeout, &timeout, window, cx);
    }

    /// Asks about (or writes) `c`; a written change empties its editor.
    pub(super) fn ask_compound(
        &mut self,
        c: Compound,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &mut self.model else { return };
        self.notice = None;
        self.editors.browser.allow_file = false;
        if m.compound(c.clone()) == Outcome::Saved {
            self.compound_saved(&c, window, cx);
        }
        cx.notify();
    }

    pub(super) fn compound_saved(
        &mut self,
        c: &Compound,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match c {
            Compound::Hook { .. } => self.hook_clear(window, cx),
            Compound::Check { .. } => self.check_clear(window, cx),
            Compound::Notify(_) => self.editors_seed(window, cx),
            Compound::Login { .. } => self.login_saved(c, window, cx),
            Compound::Profile { .. } => self.profile_clear(window, cx),
            Compound::Approve { .. } => {}
            Compound::Env { .. } => self.env_clear(window, cx),
        }
    }

    fn hook_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editors.hook = None;
        self.editors.fail_open = false;
        for i in [
            &self.editors.matcher,
            &self.editors.command,
            &self.editors.condition,
            &self.editors.timeout,
        ] {
            set_line(&i.clone(), "", window, cx);
        }
    }

    fn hook_edit(&mut self, at: HookAt, window: &mut Window, cx: &mut Context<Self>) {
        self.hook_clear(window, cx);
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let e = &mut self.editors;
        e.event = HOOK_EVENTS
            .into_iter()
            .find(|x| *x == at.event)
            .unwrap_or(HOOK_EVENTS[0]);
        e.fail_open = at.hook["fail_open"] == true;
        let timeout = at.hook["timeout"]
            .as_u64()
            .map(|t| t.to_string())
            .unwrap_or_default();
        for (input, v) in [
            (e.matcher.clone(), text(&at.group["matcher"])),
            (e.command.clone(), text(&at.hook["command"])),
            (e.condition.clone(), text(&at.hook["if"])),
            (e.timeout.clone(), timeout),
        ] {
            set_line(&input, &v, window, cx);
        }
        self.editors.hook = Some(at);
        cx.notify();
    }

    pub(super) fn hook_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let e = &self.editors;
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        let new = HookForm {
            event: e.event.into(),
            matcher: v(&e.matcher),
            command: v(&e.command),
            condition: v(&e.condition),
            timeout: v(&e.timeout),
            fail_open: e.fail_open,
        };
        let c = Compound::Hook {
            old: e.hook.clone(),
            new: Some(new),
        };
        self.ask_compound(c, window, cx);
    }

    fn check_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editors.check = None;
        for i in [
            &self.editors.check_id,
            &self.editors.check_text,
            &self.editors.check_command,
        ] {
            set_line(&i.clone(), "", window, cx);
        }
    }

    fn check_edit(&mut self, old: Value, window: &mut Window, cx: &mut Context<Self>) {
        let text = |k: &str| old[k].as_str().unwrap_or_default().to_string();
        let command = old
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| text("command"));
        for (input, v) in [
            (self.editors.check_id.clone(), text("id")),
            (self.editors.check_text.clone(), text("text")),
            (self.editors.check_command.clone(), command),
        ] {
            set_line(&input, &v, window, cx);
        }
        self.editors.check = Some(old);
        cx.notify();
    }

    pub(super) fn check_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let e = &self.editors;
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        let new = CheckForm {
            id: v(&e.check_id),
            text: v(&e.check_text),
            command: v(&e.check_command),
        };
        let c = Compound::Check {
            old: e.check.clone(),
            new: Some(new),
        };
        self.ask_compound(c, window, cx);
    }

    pub(super) fn notify_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let e = &self.editors;
        let form = NotifyForm {
            kind: e.notify_kind.into(),
            command: e.notify_command.read(cx).value().to_string(),
            timeout: e.notify_timeout.read(cx).value().to_string(),
            network: e.network,
            include_text: e.include_text,
        };
        self.ask_compound(Compound::Notify(Some(form)), window, cx);
    }

    pub(super) fn error_of(&self, m: &Model, key: &str) -> Option<AnyElement> {
        m.errors.get(key).map(|e| {
            small(san(e), t::ERROR)
                .debug_selector({
                    let key = format!("error-{key}");
                    move || key.clone()
                })
                .into_any_element()
        })
    }

    pub(super) fn hooks_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![anchor(&["hooks"])];
        let mut n = 0;
        for (origin, v) in m.store.layers(&["hooks"]) {
            for (event, groups) in v.as_object().into_iter().flatten() {
                for group in groups.as_array().into_iter().flatten() {
                    for hook in group["hooks"].as_array().into_iter().flatten() {
                        let command = hook["command"].as_str().unwrap_or_default();
                        let matcher = group["matcher"].as_str().filter(|m| !m.is_empty());
                        let mut lines = vec![san(&format!(
                            "{event}{}",
                            matcher.map(|m| format!(" [{m}]")).unwrap_or_default()
                        ))];
                        lines.extend(command.lines().map(san));
                        if let Some(c) = hook["if"].as_str() {
                            lines.push(san(&format!("only if {c}")));
                        }
                        if matches!(origin, Origin::Project | Origin::Local) && !m.trusted_project()
                        {
                            lines.push("not run: the project is not trusted".into());
                        }
                        let mut buttons = vec![];
                        if origin == Origin::User {
                            let at = HookAt {
                                event: event.clone(),
                                group: group.clone(),
                                hook: hook.clone(),
                            };
                            // a command of several lines is not squeezed into one box
                            if !command.chars().any(char::is_control) {
                                let at = at.clone();
                                buttons.push(
                                    button(format!("hook-edit-{n}"), "Edit", false).on_click(
                                        cx.listener(move |this, _: &ClickEvent, w, cx| {
                                            this.hook_edit(at.clone(), w, cx)
                                        }),
                                    ),
                                );
                            }
                            buttons.push(button(format!("hook-rm-{n}"), "Remove", false).on_click(
                                cx.listener(move |this, _: &ClickEvent, w, cx| {
                                    let c = Compound::Hook {
                                        old: Some(at.clone()),
                                        new: None,
                                    };
                                    this.ask_compound(c, w, cx)
                                }),
                            ));
                        }
                        n += 1;
                        let other = (origin != Origin::User).then(|| origin_label(origin));
                        out.push(entry_row(lines, other, buttons));
                    }
                }
            }
        }
        if n == 0 {
            out.push(note("No hooks.", t::MUTED));
        }
        let editing = self.editors.hook.is_some();
        out.push(label(if editing { "Edit hook" } else { "Add a hook" }));
        out.push(choices(
            "hook-event",
            &HOOK_EVENTS,
            |e| e == self.editors.event,
            |this, e, _, _| this.editors.event = e,
            cx,
        ));
        for (text, input) in [
            ("Matcher", &self.editors.matcher),
            (
                "Command (run by your shell, with your rights, outside the sandbox)",
                &self.editors.command,
            ),
            ("Only if", &self.editors.condition),
            ("Timeout", &self.editors.timeout),
        ] {
            out.push(label(text));
            out.push(Input::new(input).into_any_element());
        }
        out.push(toggle(
            "hook-fail-open",
            "Fail open: a failing hook does not block the call (PreToolUse, UserPromptSubmit)",
            self.editors.fail_open,
            |this| this.editors.fail_open = !this.editors.fail_open,
            cx,
        ));
        out.extend(self.error_of(m, "hooks"));
        let mut actions = div().flex().gap(px(8.)).mt(px(6.)).child(
            button("hook-save", "Save hook", true)
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.hook_save(w, cx))),
        );
        if editing {
            actions = actions.child(button("hook-cancel", "Cancel edit", false).on_click(
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.hook_clear(w, cx);
                    cx.notify();
                }),
            ));
        }
        out.push(actions.into_any_element());
        out
    }

    pub(super) fn checks_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        const KEY: &str = "synt.verification.checks";
        let mut out = vec![
            anchor(&[KEY]),
            note(
                "Commands that must pass before a task counts as verified; they run in the session's sandbox.",
                t::MUTED,
            ),
        ];
        let mut n = 0;
        for (origin, v) in m.store.layers(&["synt", "verification", "checks"]) {
            for check in v.as_array().into_iter().flatten() {
                let command = check
                    .as_str()
                    .or_else(|| check["command"].as_str())
                    .unwrap_or_default();
                let name = [check["id"].as_str(), check["text"].as_str()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(": ");
                let mut lines = vec![san(command)];
                if !name.is_empty() {
                    lines.push(san(&name));
                }
                let mut buttons = vec![];
                if origin == Origin::User {
                    let (a, b) = (check.clone(), check.clone());
                    if !command.chars().any(char::is_control) {
                        buttons.push(button(format!("check-edit-{n}"), "Edit", false).on_click(
                            cx.listener(move |this, _: &ClickEvent, w, cx| {
                                this.check_edit(a.clone(), w, cx)
                            }),
                        ));
                    }
                    buttons.push(button(format!("check-rm-{n}"), "Remove", false).on_click(
                        cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let c = Compound::Check {
                                old: Some(b.clone()),
                                new: None,
                            };
                            this.ask_compound(c, w, cx)
                        }),
                    ));
                }
                n += 1;
                let other = (origin != Origin::User).then(|| origin_label(origin));
                out.push(entry_row(lines, other, buttons));
            }
        }
        if n == 0 {
            out.push(note("No required checks.", t::MUTED));
        }
        for (text, input) in [
            ("Command", &self.editors.check_command),
            ("Name", &self.editors.check_id),
            ("Description", &self.editors.check_text),
        ] {
            out.push(label(text));
            out.push(Input::new(input).into_any_element());
        }
        out.extend(self.error_of(m, KEY));
        let mut actions = div().flex().gap(px(8.)).mt(px(6.)).child(
            button("check-save", "Save check", true)
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.check_save(w, cx))),
        );
        if self.editors.check.is_some() {
            actions = actions.child(button("check-cancel", "Cancel edit", false).on_click(
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.check_clear(w, cx);
                    cx.notify();
                }),
            ));
        }
        out.push(actions.into_any_element());
        out
    }

    pub(super) fn notify_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        const KEY: &str = "synt.notify";
        let mut out = vec![
            anchor(&[
                "synt.notify.kind",
                "synt.notify.command",
                "synt.notify.timeout_secs",
                "synt.notify.network",
                "synt.notify.include_text",
            ]),
            note(
                "An unattended run (synt run, Super Agent) starts this program with a JSON event on its input. It runs in the sandbox, without keys.",
                t::MUTED,
            ),
        ];
        let layers = m.store.layers(&["synt", "notify"]);
        if let Some((_, v)) = layers.iter().find(|(o, _)| *o == Origin::Managed) {
            out.push(note(
                format!(
                    "Set by the managed settings file, which wins: {}",
                    san(&v.to_string())
                ),
                t::WARN,
            ));
            return out;
        }
        let set = layers.iter().any(|(o, _)| *o == Origin::User);
        out.push(note(
            if set {
                "Notifications are set in your settings."
            } else {
                "Notifications are off."
            },
            t::TEXT,
        ));
        out.push(choices(
            "notify-kind",
            &["command", "desktop"],
            |k| k == self.editors.notify_kind,
            |this, k, _, _| this.editors.notify_kind = k,
            cx,
        ));
        if self.editors.notify_kind == "desktop" {
            out.push(note(
                "The desktop app has no notifier yet: with this kind nothing is sent.",
                t::WARN,
            ));
        } else {
            out.push(label("Command: the program, then one argument per line"));
            out.push(Textarea::new(&self.editors.notify_command).into_any_element());
        }
        out.push(label("Timeout (seconds, 1 to 60)"));
        out.push(Input::new(&self.editors.notify_timeout).into_any_element());
        out.push(toggle(
            "notify-network",
            "Let the command use the network",
            self.editors.network,
            |this| this.editors.network = !this.editors.network,
            cx,
        ));
        out.push(toggle(
            "notify-text",
            "Send the redacted stop reason text, not only a code",
            self.editors.include_text,
            |this| this.editors.include_text = !this.editors.include_text,
            cx,
        ));
        out.extend(self.error_of(m, KEY));
        let mut actions = div().flex().gap(px(8.)).mt(px(6.)).child(
            button("notify-save", "Save notifications", true)
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.notify_save(w, cx))),
        );
        if set {
            actions = actions.child(
                button("notify-off", "Turn off", false).on_click(cx.listener(
                    |this, _: &ClickEvent, w, cx| this.ask_compound(Compound::Notify(None), w, cx),
                )),
            );
        }
        out.push(actions.into_any_element());
        out
    }

    fn env_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editors.env = None;
        for i in [&self.editors.env_name, &self.editors.env_value] {
            set_line(&i.clone(), "", window, cx);
        }
    }

    pub(super) fn env_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let e = &self.editors;
        let name = e.env_name.read(cx).value().trim().to_string();
        let old = match &e.env {
            Some((n, v)) if *n == name => Some(v.clone()),
            _ => None,
        };
        let new = Some(e.env_value.read(cx).value().to_string());
        self.ask_compound(Compound::Env { name, old, new }, window, cx);
    }

    pub(super) fn env_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![
            anchor(&["env"]),
            note(
                "Variables the agent's commands, your hooks and the checks start with. Names that look like secrets are refused.",
                t::MUTED,
            ),
        ];
        let mut n = 0;
        for (origin, v) in m.store.layers(&["env"]) {
            for (name, value) in v.as_object().into_iter().flatten() {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), String::from);
                let mut lines = vec![san(&format!("{name}={text}"))];
                if matches!(origin, Origin::Project | Origin::Local) && !m.trusted_project() {
                    lines.push("not set: the project is not trusted".into());
                }
                let mut buttons = vec![];
                if origin == Origin::User {
                    let (k, old, shown) = (name.clone(), value.clone(), text.clone());
                    if !text.chars().any(char::is_control) {
                        buttons.push(button(format!("env-edit-{n}"), "Edit", false).on_click(
                            cx.listener(move |this, _: &ClickEvent, w, cx| {
                                let (a, b) = (
                                    this.editors.env_name.clone(),
                                    this.editors.env_value.clone(),
                                );
                                set_line(&a, &k, w, cx);
                                set_line(&b, &shown, w, cx);
                                this.editors.env = Some((k.clone(), old.clone()));
                                cx.notify();
                            }),
                        ));
                    }
                    let (name, old) = (name.clone(), value.clone());
                    buttons.push(button(format!("env-rm-{n}"), "Remove", false).on_click(
                        cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let c = Compound::Env {
                                name: name.clone(),
                                old: Some(old.clone()),
                                new: None,
                            };
                            this.ask_compound(c, w, cx)
                        }),
                    ));
                }
                n += 1;
                let other = (origin != Origin::User).then(|| origin_label(origin));
                out.push(entry_row(lines, other, buttons));
            }
        }
        if n == 0 {
            out.push(note("No variables.", t::MUTED));
        }
        for (text, input) in [
            ("Name", &self.editors.env_name),
            ("Value", &self.editors.env_value),
        ] {
            out.push(label(text));
            out.push(Input::new(input).into_any_element());
        }
        out.extend(self.error_of(m, "env"));
        out.push(
            div()
                .flex()
                .mt(px(6.))
                .child(
                    button("env-save", "Save variable", true)
                        .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.env_save(w, cx))),
                )
                .into_any_element(),
        );
        out
    }

    /// Lines shown above the rows of a section when the engine does not read this computer's file.
    pub(super) fn wsl_note(m: &Model) -> Option<(&'static str, Vec<AnyElement>)> {
        m.providers_in_wsl().then(|| {
            (
                "WSL",
                vec![note(
                    "The engine runs in WSL and reads the settings.json inside WSL: what is set here does not apply to its sessions.",
                    t::WARN,
                )],
            )
        })
    }
}
