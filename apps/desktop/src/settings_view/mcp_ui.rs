//! The MCP section (docs/specs/settings-ui.md 4.4, slice 5): the servers of the user `synt.json`
//! with an editor whose pasted keys go to the key store, and the approval of project servers.
//! `synthesis_app::mcp_cfg` checks and writes; this file holds the inputs, the questions and the
//! painting. Nothing is written without the click that follows the exact command or address.

use gpui::{
    AnyElement, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use serde_json::Value;
use synthesis_app::mcp_cfg::{self, Form, Pasted, Server};
use synthesis_cli_ui_render::theme as t;
use synthesis_config::secrets::{SecretText, SetError};
use synthesis_harness::sanitize_for_display as san;

use super::model::{Model, Outcome};
use super::{SettingsView, alpha, badge, btn, overlay, ring, small};
use crate::theme::hsla;

pub(super) const TRANSPORTS: [&str; 3] = ["stdio", "http", "sse"];

/// A write that waits for the person to read what runs.
#[derive(Clone)]
pub(super) enum Action {
    Save {
        form: Form,
        pasted: Vec<Pasted>,
        seen: Option<Value>,
    },
    Enable {
        name: String,
        seen: Value,
    },
    Remove {
        name: String,
    },
}

#[derive(Clone)]
pub(super) struct Ask {
    pub title: String,
    pub reason: String,
    /// What runs or is called, in full.
    pub preview: String,
    pub action: Action,
    /// The person agrees to an unencrypted file with this click.
    pub allow_file: bool,
}

pub(super) struct McpUi {
    pub name: Entity<InputState>,
    pub command: Entity<InputState>,
    pub url: Entity<InputState>,
    pub args: Entity<TextareaState>,
    pub env: Entity<TextareaState>,
    pub headers: Entity<TextareaState>,
    pub read_tools: Entity<InputState>,
    pub write_tools: Entity<InputState>,
    pub key: Entity<InputState>,
    /// Masked.
    pub value: Entity<InputState>,
    pub transport: &'static str,
    /// The server being edited, with its entry as it was read.
    pub editing: Option<(String, Value)>,
    /// Names whose saved value the form keeps.
    pub saved: Vec<String>,
    /// Pasted values waiting for Save.
    pub pasted: Vec<Pasted>,
    pub error: Option<String>,
    pub ask: Option<Ask>,
    busy: bool,
    /// Counts the times the editor was left: a store reply from before changes no field.
    left: u64,
}

fn line(
    ph: &'static str,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(ph))
}

fn area(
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

fn masked(window: &mut Window, cx: &mut Context<SettingsView>) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Paste the value")
            .masked(true)
    })
}

impl McpUi {
    pub fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        McpUi {
            name: line("docs", window, cx),
            command: line("npx", window, cx),
            url: line("https://example.com/mcp", window, cx),
            args: area("one argument per line", window, cx),
            env: area("NAME=value or NAME=${VAR}, one per line", window, cx),
            headers: area("Name: ${VAR}, one per line", window, cx),
            read_tools: line("tool names, comma separated", window, cx),
            write_tools: line("tool names, comma separated", window, cx),
            key: line("DOCS_TOKEN or Authorization", window, cx),
            value: masked(window, cx),
            transport: "stdio",
            editing: None,
            saved: vec![],
            pasted: vec![],
            error: None,
            ask: None,
            busy: false,
            left: 0,
        }
    }

    /// The section was left: no pasted value and no question stays.
    pub fn wipe(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.value = masked(window, cx);
        self.pasted.clear();
        self.ask = None;
        self.left += 1;
    }
}

fn comma(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

impl SettingsView {
    /// An empty editor (a new server).
    pub(super) fn mcp_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let left = self.mcp.left + 1;
        let busy = self.mcp.busy;
        self.mcp = McpUi::new(window, cx);
        (self.mcp.left, self.mcp.busy) = (left, busy);
        cx.notify();
    }

    fn mcp_edit(&mut self, s: &Server, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = s.form.clone() else { return };
        self.mcp_clear(window, cx);
        let (read, write) = self
            .model
            .as_ref()
            .map(|m| m.store.server_tools(&s.name))
            .unwrap_or_default();
        let ui = &mut self.mcp;
        for (input, text) in [
            (&ui.name, form.name.clone()),
            (&ui.command, form.command.clone()),
            (&ui.url, form.url.clone()),
            (&ui.read_tools, read.join(", ")),
            (&ui.write_tools, write.join(", ")),
        ] {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        for (input, text) in [
            (&ui.args, form.args.clone()),
            (&ui.env, form.env.clone()),
            (&ui.headers, form.headers.clone()),
        ] {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        ui.transport = TRANSPORTS
            .into_iter()
            .find(|t| *t == form.transport)
            .unwrap_or("http");
        ui.saved = form.saved;
        ui.editing = Some((s.name.clone(), s.entry.clone()));
        cx.notify();
    }

    fn mcp_form(&self, cx: &gpui::App) -> Form {
        let ui = &self.mcp;
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        let a = |i: &Entity<TextareaState>| i.read(cx).value().to_string();
        Form {
            name: v(&ui.name).trim().into(),
            transport: ui.transport.into(),
            command: v(&ui.command),
            args: a(&ui.args),
            url: v(&ui.url),
            env: a(&ui.env),
            headers: a(&ui.headers),
            saved: ui.saved.clone(),
            // a server keeps being off until it is turned on
            enabled: ui
                .editing
                .as_ref()
                .is_none_or(|(_, e)| e["enabled"] != Value::Bool(false)),
        }
    }

    /// Moves a typed key and value to the pasted list; `false`: something is missing.
    pub(super) fn mcp_add_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let key = self.mcp.key.read(cx).value().trim().to_string();
        let value = SecretText::new(self.mcp.value.read(cx).value().to_string());
        if key.is_empty() && value.expose().is_empty() {
            return true;
        }
        if key.is_empty() || value.expose().is_empty() {
            self.mcp.error = Some("saved key: give both the name and the value".into());
            cx.notify();
            return false;
        }
        // a value pasted again replaces the one kept from before
        self.mcp.saved.retain(|k| k != &key);
        self.mcp.pasted.retain(|p| p.key != key);
        self.mcp.pasted.push(Pasted { key, value });
        self.mcp.key.update(cx, |s, cx| s.set_value("", window, cx));
        // a new input: the old buffer and its undo history are dropped with it
        self.mcp.value = masked(window, cx);
        self.mcp.error = None;
        cx.notify();
        true
    }

    /// "Save server": checks the form and shows what will run.
    pub(super) fn mcp_ask_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mcp_add_secret(window, cx) {
            return;
        }
        let form = self.mcp_form(cx);
        let Some(m) = &self.model else { return };
        let seen = self.mcp.editing.as_ref().map(|(_, e)| e.clone());
        match m.mcp_check(&form, &self.mcp.pasted) {
            Err(e) => self.mcp.error = Some(e),
            Ok(preview) => {
                self.mcp.error = None;
                let reason = if form.transport == "stdio" {
                    "Synthesis will start this program with your rights (inside the sandbox settings of the server) in new sessions."
                } else {
                    "New sessions will connect to this address and send it the headers below."
                };
                self.mcp.ask = Some(Ask {
                    title: format!("Save MCP server {}?", form.name),
                    reason: reason.into(),
                    preview,
                    action: Action::Save {
                        form,
                        pasted: self.mcp.pasted.clone(),
                        seen,
                    },
                    allow_file: false,
                });
            }
        }
        cx.notify();
    }

    fn mcp_toggle(&mut self, s: &Server, cx: &mut Context<Self>) {
        if s.enabled {
            // turning off only narrows
            let Some(m) = &mut self.model else { return };
            self.mcp.error = m.mcp_enable(&s.name, &s.entry, false).err();
        } else {
            self.mcp.ask = Some(Ask {
                title: format!("Turn on MCP server {}?", s.name),
                reason: "New sessions will start or connect to it.".into(),
                preview: mcp_cfg::preview_entry(&s.name, &s.entry),
                action: Action::Enable {
                    name: s.name.clone(),
                    seen: s.entry.clone(),
                },
                allow_file: false,
            });
        }
        cx.notify();
    }

    /// The person said yes to the open question.
    pub(super) fn mcp_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mcp.busy {
            return;
        }
        let Some(ask) = self.mcp.ask.take() else {
            return;
        };
        let Some(m) = &mut self.model else { return };
        match ask.action.clone() {
            Action::Enable { name, seen } => {
                self.mcp.error = m.mcp_enable(&name, &seen, true).err();
            }
            Action::Remove { name } => match m.remove_mcp(&name) {
                Ok(()) => {
                    self.notice = Some(format!("Removed MCP server {name}."));
                    self.mcp_clear(window, cx);
                }
                Err(e) => self.mcp.error = Some(e),
            },
            Action::Save { form, pasted, seen } => {
                let (home, secrets) = match m.mcp_target() {
                    Ok(t) => t,
                    Err(e) => {
                        self.mcp.error = Some(e);
                        cx.notify();
                        return;
                    }
                };
                self.mcp.busy = true;
                let left = self.mcp.left;
                let allow_file = ask.allow_file;
                // off the UI thread: the system may ask to unlock its store
                let job = cx.background_executor().spawn(async move {
                    mcp_cfg::save(&home, &secrets, &form, &pasted, seen.as_ref(), allow_file)
                });
                cx.spawn_in(window, async move |this, cx| {
                    let r = job.await;
                    let _ = this.update_in(cx, |v, window, cx| {
                        v.mcp.busy = false;
                        let here = v.mcp.left == left;
                        match r {
                            Ok(()) => {
                                if let Some(m) = &mut v.model {
                                    m.mcp_saved();
                                }
                                v.notice = Some(
                                    "Saved the MCP server. It starts with the next session.".into(),
                                );
                                if here {
                                    v.mcp_clear(window, cx);
                                }
                            }
                            Err(SetError::NoSecureStore(why)) if here => {
                                v.mcp.ask = Some(Ask {
                                    title: "Save the value unencrypted?".into(),
                                    reason: format!("No secure storage is available on this computer ({why}). Save the value unencrypted in your Synthesis folder? Programs running as you can read it."),
                                    allow_file: true,
                                    ..ask
                                });
                            }
                            Err(e) => v.mcp.error = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    pub(super) fn mcp_dialog(&self, avail: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let a = self.mcp.ask.as_ref()?;
        let content = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_color(hsla(t::WARN)).child(a.reason.clone()))
            .child(
                div()
                    .id("mcp-ask-preview")
                    .debug_selector(|| "mcp-ask-preview".to_string())
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .p(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(hsla(t::BORDER))
                    .text_size(px(11.5))
                    .text_color(hsla(t::TEXT_STRONG))
                    .child(a.preview.clone()),
            );
        let yes = match (&a.action, a.allow_file) {
            (_, true) => "Save unencrypted",
            (Action::Save { .. }, _) => "Save server",
            (Action::Enable { .. }, _) => "Turn on",
            (Action::Remove { .. }, _) => "Remove",
        };
        Some(
            overlay(
                "mcp-ask",
                avail,
                a.title.clone(),
                content,
                vec![
                    btn("mcp-ask-no", "Cancel", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.mcp.ask = None;
                            cx.notify();
                        },
                    )),
                    btn("mcp-ask-yes", yes, true)
                        .debug_selector(|| "mcp-ask-yes".to_string())
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, w, cx| this.mcp_confirm(w, cx)),
                        ),
                ],
            )
            .into_any_element(),
        )
    }

    fn mcp_server_row(&self, i: usize, s: &Server, cx: &mut Context<Self>) -> AnyElement {
        let button = |what: &str, label: &str| {
            let id = format!("mcp-{what}-{i}");
            let selector = id.clone();
            btn(id, label, false)
                .debug_selector(move || selector.clone())
                .tab_index(0)
                .focus_visible(ring)
        };
        let (a, b, c) = (s.clone(), s.clone(), s.name.clone());
        let mut head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(12.))
                    .text_color(hsla(t::TEXT_STRONG))
                    .child(s.name.clone()),
            )
            .child(badge(
                if s.enabled { "on" } else { "off" },
                if s.enabled { t::SUCCESS } else { t::MUTED },
            ))
            .child(
                button("toggle", if s.enabled { "Turn off" } else { "Turn on" }).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.mcp_toggle(&a, cx)),
                ),
            );
        if s.form.is_some() {
            head = head.child(button("edit", "Edit").on_click(
                cx.listener(move |this, _: &ClickEvent, w, cx| this.mcp_edit(&b, w, cx)),
            ));
        }
        head = head.child(button("rm", "Remove").on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.mcp.ask = Some(Ask {
                    title: format!("Remove MCP server {c}?"),
                    reason: "Its entry in synt.json and every key saved for it are deleted.".into(),
                    preview: c.clone(),
                    action: Action::Remove { name: c.clone() },
                    allow_file: false,
                });
                cx.notify();
            },
        )));
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .py(px(4.))
            .child(head)
            .child(small(mcp_cfg::preview_entry(&s.name, &s.entry), t::MUTED));
        for (key, fits) in &s.saved {
            if !fits {
                col = col.child(small(
                    format!(
                        "{}: its saved key does not fit this definition, so the server will not start. Edit and paste it again.",
                        san(key)
                    ),
                    t::ERROR,
                ));
            }
        }
        if s.form.is_none() {
            col = col.child(small(
                "Written by hand in a shape this editor does not rewrite; it can be turned off or removed.",
                t::MUTED,
            ));
        }
        col.into_any_element()
    }

    pub(super) fn mcp_blocks(
        &self,
        m: &Model,
        cx: &mut Context<Self>,
    ) -> Vec<(&'static str, Vec<AnyElement>)> {
        let note = |text: &str, c: t::Rgb| small(text.to_string(), c).into_any_element();
        let servers = match &m.mcp_user {
            Ok(s) => s,
            Err(e) => return vec![("Servers", vec![note(e, t::MUTED)])],
        };
        let label = |text: &str| {
            small(text.to_string(), t::MUTED)
                .mt(px(6.))
                .into_any_element()
        };
        let button = |id: &'static str, text: &str, primary: bool| {
            btn(id, text, primary)
                .debug_selector(move || id.to_string())
                .tab_index(0)
                .focus_visible(ring)
        };

        let mut list: Vec<AnyElement> = vec![];
        if servers.is_empty() && m.mcp.iter().all(|s| s.scope == "user") {
            list.push(note("None configured.", t::MUTED));
        }
        for (i, s) in servers.iter().enumerate() {
            list.push(self.mcp_server_row(i, s, cx));
        }
        // from other places than `mcpServers` of the user file
        for s in m
            .mcp
            .iter()
            .filter(|s| s.scope != "project" && !servers.iter().any(|u| u.name == s.name))
        {
            list.push(note(
                &format!(
                    "{} ({}, {}): {}  (not edited here)",
                    san(&s.name),
                    san(&s.scope),
                    s.transport,
                    san(&s.target)
                ),
                t::MUTED,
            ));
        }

        let ui = &self.mcp;
        let mut form: Vec<AnyElement> = vec![];
        let mut seg = div()
            .flex()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(9.))
            .bg(alpha(t::TEXT, 0.07))
            .w_full();
        for o in TRANSPORTS {
            let on = ui.transport == o;
            seg = seg.child(
                div()
                    .id(gpui::SharedString::from(format!("mcp-tr-{o}")))
                    .debug_selector(move || format!("mcp-tr-{o}"))
                    .flex_1()
                    .flex()
                    .justify_center()
                    .py(px(4.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(hsla(if on { t::TEXT_STRONG } else { t::MUTED }))
                    .when(on, |d| d.bg(alpha(t::ACCENT, 0.24)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        // a saved name belongs to env or to headers
                        if (o == "stdio") != (this.mcp.transport == "stdio") {
                            this.mcp.saved.clear();
                            this.mcp.pasted.clear();
                        }
                        this.mcp.transport = o;
                        cx.notify();
                    }))
                    .child(o),
            );
        }
        form.push(label("Name (cannot change later)"));
        form.push(
            Input::new(&ui.name)
                .disabled(ui.editing.is_some())
                .into_any_element(),
        );
        form.push(seg.into_any_element());
        let stdio = ui.transport == "stdio";
        if stdio {
            form.push(label("Program"));
            form.push(Input::new(&ui.command).into_any_element());
            form.push(label("Arguments, one per line (spaces are kept)"));
            form.push(Textarea::new(&ui.args).into_any_element());
            form.push(label("Environment (no keys here: save them below)"));
            form.push(Textarea::new(&ui.env).into_any_element());
        } else {
            form.push(label("URL"));
            form.push(Input::new(&ui.url).into_any_element());
            form.push(label("Headers (no keys here: save them below)"));
            form.push(Textarea::new(&ui.headers).into_any_element());
        }
        form.push(label(if stdio {
            "Saved keys: environment variable name and value. Kept in the key store, used only for exactly this program, arguments and environment."
        } else {
            "Saved keys: header name and whole value (for example Bearer ...). Kept in the key store, used only for exactly this address and headers."
        }));
        let chips = ui.saved.iter().map(|k| (k.clone(), "saved")).chain(
            ui.pasted
                .iter()
                .map(|p| (p.key.clone(), "new, not saved yet")),
        );
        for (i, (key, state)) in chips.enumerate() {
            let k = key.clone();
            form.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(hsla(t::TEXT_STRONG))
                            .child(format!(
                                "{}  \u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}  ({state})",
                                san(&key)
                            )),
                    )
                    .child(
                        btn(format!("mcp-key-rm-{i}"), "Remove", false).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.mcp.saved.retain(|x| x != &k);
                                this.mcp.pasted.retain(|x| x.key != k);
                                cx.notify();
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
        form.push(
            div()
                .flex()
                .gap(px(8.))
                .child(div().w(px(200.)).flex_none().child(Input::new(&ui.key)))
                .child(div().flex_1().min_w(px(0.)).child(Input::new(&ui.value)))
                .child(
                    button("mcp-key-add", "Add key", false).on_click(cx.listener(
                        |this, _: &ClickEvent, w, cx| {
                            this.mcp_add_secret(w, cx);
                        },
                    )),
                )
                .into_any_element(),
        );
        if let Some(e) = &ui.error {
            form.push(
                small(e.clone(), t::ERROR)
                    .debug_selector(|| "mcp-error".to_string())
                    .into_any_element(),
            );
        }
        form.push(
            div()
                .flex()
                .gap(px(8.))
                .mt(px(8.))
                .child(
                    button("mcp-save", "Save server...", true).on_click(
                        cx.listener(|this, _: &ClickEvent, w, cx| this.mcp_ask_save(w, cx)),
                    ),
                )
                .child(
                    button("mcp-new", "Clear", false)
                        .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.mcp_clear(w, cx))),
                )
                .into_any_element(),
        );
        if let Some((name, _)) = &ui.editing {
            let name = name.clone();
            form.push(label(
                "Tools of this server that only read (they weaken the read-before-write guard)",
            ));
            form.push(Input::new(&ui.read_tools).into_any_element());
            form.push(label("Tools of this server that write"));
            form.push(Input::new(&ui.write_tools).into_any_element());
            form.push(
                div()
                    .flex()
                    .child(button("mcp-tools-save", "Save tool lists", false).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let read = comma(&this.mcp.read_tools.read(cx).value());
                            let write = comma(&this.mcp.write_tools.read(cx).value());
                            if let Some(m) = &mut this.model {
                                match m.set_tools(&name, read, write) {
                                    Outcome::Saved => {
                                        this.notice = Some("Saved the tool lists.".into())
                                    }
                                    Outcome::Rejected => {
                                        this.mcp.error =
                                            m.errors.get(super::model::SERVER_TOOLS).cloned()
                                    }
                                    Outcome::NeedsConfirm => {}
                                }
                            }
                            cx.notify();
                        }),
                    ))
                    .into_any_element(),
            );
        }

        let mut project: Vec<AnyElement> = vec![note(
            "Servers the open project defines. One starts only when you approved exactly this definition here and the session trusts the project. Any change of it needs a new approval.",
            t::MUTED,
        )];
        if m.mcp_project.is_empty() {
            project.push(note("None.", t::MUTED));
        }
        for (i, p) in m.mcp_project.iter().enumerate() {
            let id = format!("mcp-approve-{i}");
            let selector = id.clone();
            let b = btn(
                id,
                if p.approved {
                    "Revoke approval"
                } else {
                    "Approve..."
                },
                false,
            )
            .debug_selector(move || selector.clone())
            .tab_index(0)
            .focus_visible(ring)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(m) = &mut this.model
                    && m.toggle_approval(i) == Outcome::Rejected
                {
                    this.mcp.error = m.errors.get("enabledMcpjsonServers").cloned();
                }
                cx.notify();
            }));
            project.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .py(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(12.))
                                    .text_color(hsla(t::TEXT_STRONG))
                                    .child(san(&p.approval)),
                            )
                            .child(badge(
                                if p.disabled {
                                    "disabled"
                                } else if p.approved {
                                    "approved"
                                } else {
                                    "not approved"
                                },
                                if p.approved && !p.disabled {
                                    t::SUCCESS
                                } else {
                                    t::MUTED
                                },
                            ))
                            .child(b),
                    )
                    .child(small(p.preview.clone(), t::MUTED))
                    .into_any_element(),
            );
        }
        vec![
            ("Servers", list),
            (
                if ui.editing.is_some() {
                    "Edit server"
                } else {
                    "Add a server"
                },
                form,
            ),
            ("Project servers", project),
        ]
    }
}
