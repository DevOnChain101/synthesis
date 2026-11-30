//! The saved-key controls of the Providers tab (docs/specs/settings-ui.md 3.5, 3.8): masked
//! fields, reveal, replace, delete, the unencrypted-file consent and the two built-in providers.
//! A revealed key is a plain label (nothing selects or copies it) that hides itself.

use std::time::Duration;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Icon, IconName, Sizable as _};
use synthesis_app::provider_cfg::{Draft, Entry, Import};
use synthesis_cli_ui_render::theme as t;
use synthesis_config::Protocol;
use synthesis_config::secrets::{SecretText, api_key_name, header_name, reference};

use super::model::{Model, Stored};
use super::{SettingsView, activates, alpha, badge, btn, card, overlay, ring, small};
use crate::theme::hsla;

/// How long a revealed key stays on screen.
const REVEAL: Duration = Duration::from_secs(20);
/// A saved key, not revealed: the same dots whatever its length.
const DOTS: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";
const BUILTIN: [(&str, &str, Protocol); 2] = [
    ("anthropic", "Anthropic", Protocol::Anthropic),
    ("openai", "OpenAI", Protocol::OpenAi),
];

/// Which key field.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Slot {
    Custom,
    Builtin(usize),
    /// The value of a header of the custom form.
    Header,
}

impl Slot {
    fn tag(self) -> &'static str {
        match self {
            Slot::Custom => "custom",
            Slot::Builtin(i) => BUILTIN[i].0,
            Slot::Header => "header",
        }
    }
}

/// What follows a successful save.
#[derive(Clone, Copy, Default)]
pub(super) struct After {
    pub test: bool,
}

/// A save whose key is on its way to the store.
#[derive(Clone)]
pub(super) struct Save {
    pub slot: Slot,
    pub draft: Draft,
    pub editing: bool,
    /// The name the value is saved under.
    pub name: String,
    pub value: SecretText,
    pub after: After,
}

/// What waits for the consent to an unencrypted file.
#[derive(Clone)]
pub(super) enum Waiting {
    Save(Save),
    Import { id: String, hash: String },
}

/// A masked field; leaving it hides what it revealed.
struct Field {
    input: Entity<InputState>,
    _sub: Subscription,
}

fn field(slot: Slot, window: &mut Window, cx: &mut Context<SettingsView>) -> Field {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(if slot == Slot::Header {
                "Paste the header value"
            } else {
                "Paste an API key"
            })
            .masked(true)
    });
    let _sub = cx.subscribe_in(&input, window, move |this, _, ev: &InputEvent, _, cx| {
        match ev {
            InputEvent::Blur if this.keys.revealed.as_ref().is_some_and(|r| r.0 == slot) => {
                this.keys.hide();
            }
            // the buttons follow what is typed
            InputEvent::Change => {}
            _ => return,
        }
        cx.notify();
    });
    Field { input, _sub }
}

pub(super) struct Keys {
    custom: Field,
    builtin: [Field; 2],
    header: Field,
    /// The headers of the edited provider whose value is saved, by header name.
    pub saved_headers: Vec<String>,
    /// The custom form shows the `{env:}` / `{file:}` field instead of the key field.
    pub use_ref: bool,
    /// The saved key of the provider being edited, by name.
    pub saved: Option<String>,
    /// `(field, the saved value; `None` shows what is typed)`.
    revealed: Option<(Slot, Option<SecretText>)>,
    /// Counts reveals, so an old timer or a late reply changes nothing.
    seq: u64,
    /// Counts the times the key fields were left: a store reply from before changes no field,
    /// asks nothing and starts nothing.
    left: u64,
    /// A save or import waiting for the consent to an unencrypted file: why there is no secure
    /// storage.
    pub consent: Option<(String, Waiting)>,
    /// An import the person is reading before they say yes: the provider and what is copied.
    pub import_ask: Option<(String, Import)>,
    pub after_confirm: After,
    /// A store call is running.
    busy: bool,
    builtin_error: Option<(usize, String)>,
}

impl Keys {
    pub fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Keys {
            custom: field(Slot::Custom, window, cx),
            builtin: [0, 1].map(|i| field(Slot::Builtin(i), window, cx)),
            header: field(Slot::Header, window, cx),
            saved_headers: vec![],
            use_ref: false,
            saved: None,
            revealed: None,
            seq: 0,
            left: 0,
            consent: None,
            import_ask: None,
            after_confirm: After::default(),
            busy: false,
            builtin_error: None,
        }
    }

    pub fn hide(&mut self) {
        self.revealed = None;
        self.seq += 1;
    }

    /// Drops everything typed in the key fields and a save that waits for consent.
    pub fn wipe(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.hide();
        self.left += 1;
        self.consent = None;
        self.import_ask = None;
        self.custom = field(Slot::Custom, window, cx);
        self.builtin = [0, 1].map(|i| field(Slot::Builtin(i), window, cx));
        self.header = field(Slot::Header, window, cx);
    }

    /// A new input: the old buffer and its undo history are dropped with it.
    pub fn reset_custom(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.hide();
        self.custom = field(Slot::Custom, window, cx);
        self.header = field(Slot::Header, window, cx);
        self.saved_headers.clear();
        self.saved = None;
        self.use_ref = false;
    }

    pub fn reset_builtin(&mut self, i: usize, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.hide();
        self.builtin[i] = field(Slot::Builtin(i), window, cx);
        self.builtin_error = None;
    }

    pub fn input(&self, slot: Slot) -> &Entity<InputState> {
        match slot {
            Slot::Custom => &self.custom.input,
            Slot::Builtin(i) => &self.builtin[i].input,
            Slot::Header => &self.header.input,
        }
    }

    /// What is typed in a key field, if anything.
    pub fn typed(&self, slot: Slot, cx: &gpui::App) -> Option<SecretText> {
        let v = self.input(slot).read(cx).value();
        (!v.trim().is_empty()).then(|| SecretText::new(v.to_string()))
    }

    /// An error under the form it came from.
    pub fn fail(&mut self, slot: Slot, e: String, custom: &mut Option<String>) {
        match slot {
            Slot::Custom | Slot::Header => *custom = Some(e),
            Slot::Builtin(i) => self.builtin_error = Some((i, e)),
        }
    }
}

/// The line of a provider's key: environment override, saved key, or the reference and its state.
pub(super) fn key_state(m: &Model, id: &str, e: Option<&Entry>) -> (String, t::Rgb) {
    let status = m.providers.iter().find(|k| k.provider == id);
    let wsl = if m.providers_in_wsl() {
        " (inside WSL)"
    } else {
        ""
    };
    // the flat variables win over whatever the file says
    for var in ["SYNT_AUTH_TOKEN", "SYNT_API_KEY"] {
        if status.is_some_and(|k| k.label == format!("{var} set"))
            && !e.is_some_and(|e| e.key.contains(var))
        {
            return (format!("overridden by {var} in the environment"), t::WARN);
        }
    }
    let Some(e) = e else {
        return ("no key saved".into(), t::MUTED);
    };
    match &e.saved {
        Some(s) if !s.bound => (
            "the saved key belongs to another address: enter it again".into(),
            t::ERROR,
        ),
        Some(s) => {
            let end = s
                .last4
                .as_ref()
                .map_or_else(String::new, |l| format!(", ends in {l}"));
            if s.unencrypted {
                (
                    format!("Saved unencrypted on this computer{wsl}{end}"),
                    t::WARN,
                )
            } else {
                (format!("saved in secure storage{wsl}{end}"), t::SUCCESS)
            }
        }
        None if e.key.starts_with("{secret:") => {
            ("the saved key is missing: enter it again".into(), t::ERROR)
        }
        None => (
            status.map_or(e.key.clone(), |k| format!("{} ({})", e.key, k.label)),
            t::MUTED,
        ),
    }
}

impl SettingsView {
    /// Stores the pasted key off the UI thread, then writes the provider that refers to it.
    pub(super) fn store_key(
        &mut self,
        save: Save,
        allow_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &self.model else { return };
        if self.keys.busy {
            return;
        }
        let ready = m
            .new_key(&save.draft, save.editing, &save.name, save.value.clone())
            .and_then(|key| m.key_store().map(|s| (key, s)));
        let (key, store) = match ready {
            Ok(r) => r,
            Err(e) => {
                self.keys.fail(save.slot, e, &mut self.prov_error);
                cx.notify();
                return;
            }
        };
        self.keys.busy = true;
        self.keys.hide();
        let left = self.keys.left;
        let job = cx
            .background_executor()
            .spawn(async move { store.set(&key, allow_file) });
        cx.spawn_in(window, async move |this, cx| {
            let r = job.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.keys.busy = false;
                if v.keys.left != left {
                    // a reply after the person left: the stored key still gets its provider (the
                    // Save they pressed), and nothing else happens
                    if matches!(r, Ok(Stored::Saved(_)))
                        && let Some(m) = &mut v.model
                    {
                        if let Err(e) = m.save_provider(&save.draft, save.editing) {
                            v.notice = Some(format!("The provider was not saved: {e}"));
                        }
                        cx.notify();
                    }
                    return;
                }
                match r {
                    Ok(Stored::Saved(_)) => v.write_provider(
                        save.slot,
                        &save.draft,
                        save.editing,
                        save.after,
                        window,
                        cx,
                    ),
                    Ok(Stored::NoSecureStore(why)) => {
                        v.keys.consent = Some((why, Waiting::Save(save)))
                    }
                    Err(e) => v.keys.fail(save.slot, e, &mut v.prov_error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Save of a built-in provider card.
    fn save_builtin(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (id, _, protocol) = BUILTIN[i];
        let Some(value) = self.keys.typed(Slot::Builtin(i), cx) else {
            self.keys.builtin_error = Some((i, "Paste a key first.".into()));
            cx.notify();
            return;
        };
        let draft = Draft {
            id: id.into(),
            protocol,
            api_key: reference(&api_key_name(id)),
            ..Default::default()
        };
        self.store_key(
            Save {
                slot: Slot::Builtin(i),
                draft,
                editing: true,
                name: api_key_name(id),
                value,
                after: After::default(),
            },
            false,
            window,
            cx,
        );
    }

    /// Copies the key into the store off the UI thread (the person said yes to the dialog).
    pub(super) fn import_key(
        &mut self,
        id: String,
        hash: String,
        allow_file: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &self.model else { return };
        if self.keys.busy {
            return;
        }
        let store = match m.key_store() {
            Ok(s) => s,
            Err(e) => {
                self.prov_error = Some(e);
                return cx.notify();
            }
        };
        self.keys.busy = true;
        let left = self.keys.left;
        let (job_id, job_hash) = (id.clone(), hash.clone());
        let job = cx
            .background_executor()
            .spawn(async move { store.import(&job_id, &job_hash, allow_file) });
        cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                v.keys.busy = false;
                let here = v.keys.left == left;
                match r {
                    Ok(Stored::Saved(_)) => {
                        v.notice = Some(format!(
                            "Saved the key of {id} into secure storage. Remove the old variable, file or auth.json entry yourself once it works."
                        ));
                    }
                    Ok(Stored::NoSecureStore(why)) if here => {
                        v.keys.consent = Some((why, Waiting::Import { id, hash }));
                    }
                    Ok(Stored::NoSecureStore(_)) => {}
                    Err(e) => v.notice = Some(format!("The key of {id} was not imported: {e}")),
                }
                if let Some(m) = &mut v.model {
                    m.keys_changed();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Under a provider: what can be copied into secure storage, or why it cannot.
    pub(super) fn import_row(
        &self,
        m: &Model,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let row = match m.imports.get(id)? {
            Err(e) => {
                small(format!("Cannot save into secure storage: {e}"), t::MUTED).into_any_element()
            }
            Ok(plan) => {
                let (id, plan2) = (id.to_string(), plan.clone());
                let selector = format!("import-{id}");
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        btn(selector.clone(), "Save into secure storage", false)
                            .debug_selector(move || selector.clone())
                            .tab_index(0)
                            .focus_visible(ring)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.keys.import_ask = Some((id.clone(), plan2.clone()));
                                cx.notify();
                            })),
                    )
                    .child(small(format!("from {}", plan.from), t::MUTED))
                    .into_any_element()
            }
        };
        Some(row)
    }

    /// What is copied and where it will be sent, before anything is read.
    pub(super) fn import_dialog(&self, avail: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, plan) = self.keys.import_ask.as_ref()?;
        Some(
            overlay(
                "import-ask",
                avail,
                format!("Save the key of {id} into secure storage?"),
                div().text_color(hsla(t::TEXT)).child(plan.text.clone()),
                vec![
                    btn("import-no", "Cancel", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.keys.import_ask = None;
                            cx.notify();
                        },
                    )),
                    btn("import-yes", "Save into secure storage", true)
                        .debug_selector(|| "import-yes".to_string())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some((id, plan)) = this.keys.import_ask.take() {
                                this.import_key(id, plan.hash, false, cx);
                            }
                        })),
                ],
            )
            .into_any_element(),
        )
    }

    pub(super) fn delete_key(
        &mut self,
        slot: Slot,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &self.model else { return };
        let store = match m.key_store() {
            Ok(s) => s,
            Err(e) => return self.keys.fail(slot, e, &mut self.prov_error),
        };
        self.keys.hide();
        let left = self.keys.left;
        let name_of = name.clone();
        let job = cx
            .background_executor()
            .spawn(async move { store.delete(&name) });
        cx.spawn_in(window, async move |this, cx| {
            let r = job.await;
            let _ = this.update_in(cx, |v, window, cx| {
                if v.keys.left != left {
                    if let Some(m) = &mut v.model {
                        m.keys_changed();
                    }
                    return cx.notify();
                }
                match r {
                    Ok(()) => {
                        match slot {
                            Slot::Custom => v.keys.saved = None,
                            Slot::Builtin(i) => v.keys.reset_builtin(i, window, cx),
                            Slot::Header => v
                                .keys
                                .saved_headers
                                .retain(|h| !name_of.ends_with(&format!("/header/{h}"))),
                        }
                        v.notice = Some("Deleted the saved value.".into());
                    }
                    Err(e) => v.keys.fail(slot, e, &mut v.prov_error),
                }
                if let Some(m) = &mut v.model {
                    m.keys_changed();
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The eye: shows what is typed, else reads the saved key; hides it again after 20 s.
    pub(super) fn toggle_reveal(
        &mut self,
        slot: Slot,
        saved: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.keys.revealed.as_ref().is_some_and(|r| r.0 == slot) {
            self.keys.hide();
            cx.notify();
            return;
        }
        self.keys.hide();
        let seq = self.keys.seq;
        if self.keys.typed(slot, cx).is_some() {
            self.keys.revealed = Some((slot, None));
            self.hide_later(seq, cx);
        } else if let (Some(name), Some(m)) = (saved, &self.model) {
            let store = match m.key_store() {
                Ok(s) => s,
                Err(e) => return self.keys.fail(slot, e, &mut self.prov_error),
            };
            let job = cx
                .background_executor()
                .spawn(async move { store.reveal(&name) });
            cx.spawn(async move |this, cx| {
                let r = job.await;
                let _ = this.update(cx, |v, cx| {
                    // hidden meanwhile (closed, left, another field): the answer is dropped
                    if v.keys.seq != seq {
                        return;
                    }
                    match r {
                        Ok(value) => {
                            v.keys.revealed = Some((slot, Some(value)));
                            v.hide_later(seq, cx);
                        }
                        Err(e) => v.keys.fail(slot, e, &mut v.prov_error),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn hide_later(&self, seq: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REVEAL).await;
            let _ = this.update(cx, |v, cx| {
                if v.keys.seq == seq {
                    v.keys.hide();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The masked field with its eye and, when revealed, the value as a plain label.
    fn key_field(&self, slot: Slot, saved: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let tag = slot.tag();
        let shown = self.keys.revealed.as_ref().filter(|r| r.0 == slot);
        let value = shown.and_then(|(_, v)| match v {
            Some(v) => Some(v.clone()),
            None => self.keys.typed(slot, cx),
        });
        let name = saved.clone();
        let eye = div()
            .id(gpui::SharedString::from(format!("key-eye-{tag}")))
            .debug_selector(move || format!("key-eye-{tag}"))
            .tab_index(0)
            .focus_visible(ring)
            .flex_none()
            .p(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(hsla(t::BORDER))
            .cursor_pointer()
            .hover(|d| d.border_color(hsla(t::ACCENT)))
            .child(
                Icon::new(if shown.is_some() {
                    IconName::EyeOff
                } else {
                    IconName::Eye
                })
                .small(),
            )
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new("Show or hide the key").build(window, cx)
            })
            .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, _, cx| {
                if activates(ev) {
                    this.toggle_reveal(slot, name.clone(), cx);
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_reveal(slot, saved.clone(), cx)
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(Input::new(self.keys.input(slot))),
                    )
                    .child(eye),
            )
            .children(value.map(|v| {
                div()
                    .debug_selector(move || format!("key-revealed-{tag}"))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(alpha(t::TEXT, 0.07))
                    .text_size(px(11.5))
                    .text_color(hsla(t::TEXT_STRONG))
                    .child(v.expose().to_string())
            }))
            .into_any_element()
    }

    /// The key of the custom form: paste (masked) or, folded away, a reference.
    pub(super) fn custom_key_rows(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = vec![];
        let editing = self.prov_editing.as_deref();
        let entry = editing.and_then(|id| m.prov_entries.iter().find(|e| e.id == id));
        // the saved key as the form stands: gone from view once the address or protocol differ
        let moved = entry.is_some_and(|e| {
            let protocol = self.prov_protocol.as_str() != e.protocol;
            let url = self.prov_in[1].read(cx).value();
            let at = |u: &str| {
                synthesis_app::provider_cfg::binding_of(&e.id, self.prov_protocol, u)
                    .map(|b| b.base_url)
                    .ok()
            };
            protocol || at(&url) != at(&e.base_url) || e.saved.as_ref().is_some_and(|s| !s.bound)
        });
        let use_ref = self.keys.use_ref;
        out.push(
            small(
                if use_ref {
                    "API key reference: environment variable name or file path"
                } else {
                    "API key"
                },
                t::MUTED,
            )
            .mt(px(6.))
            .into_any_element(),
        );
        if use_ref {
            out.push(Input::new(&self.prov_in[2]).into_any_element());
        } else {
            // a key inside WSL is never sent back: only its last four characters are shown
            let saved = self
                .keys
                .saved
                .clone()
                .filter(|_| !moved && !m.providers_in_wsl());
            if self.keys.saved.is_some() {
                if moved {
                    out.push(
                        small(synthesis_app::provider_cfg::ENTER_AGAIN, t::WARN)
                            .debug_selector(|| "key-enter-again".to_string())
                            .into_any_element(),
                    );
                } else {
                    let (state, color) = key_state(m, editing.unwrap_or_default(), entry);
                    let name = self.keys.saved.clone().unwrap_or_default();
                    out.push(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                small(DOTS, t::TEXT_STRONG)
                                    .debug_selector(|| "key-saved".to_string()),
                            )
                            .child(small(state, color).flex_1().min_w(px(0.)))
                            .child(btn("key-delete-custom", "Delete key", false).on_click(
                                cx.listener(move |this, _: &ClickEvent, w, cx| {
                                    this.delete_key(Slot::Custom, name.clone(), w, cx)
                                }),
                            ))
                            .into_any_element(),
                    );
                    out.push(small("Paste a new key to replace it.", t::MUTED).into_any_element());
                }
            }
            out.push(self.key_field(Slot::Custom, saved, cx));
        }
        out.push(
            div()
                .flex()
                .mt(px(4.))
                .child(
                    btn(
                        "key-mode",
                        if use_ref {
                            "Paste a key instead"
                        } else {
                            "Advanced: use a reference instead"
                        },
                        false,
                    )
                    .debug_selector(|| "key-mode".to_string())
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                        let (use_ref, saved) = (this.keys.use_ref, this.keys.saved.take());
                        let headers = std::mem::take(&mut this.keys.saved_headers);
                        this.keys.reset_custom(w, cx);
                        this.keys.use_ref = !use_ref;
                        // back from the reference field, the saved key and headers are still there
                        this.keys.saved = saved;
                        this.keys.saved_headers = headers;
                        this.prov_in[2].update(cx, |s, cx| s.set_value("", w, cx));
                        cx.notify();
                    })),
                )
                .into_any_element(),
        );
        out
    }

    /// The saved header values of the custom form, and the boxes that add one.
    pub(super) fn header_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = vec![
            small(
                "Header with a secret value (optional): its value is saved like a key, one per Save",
                t::MUTED,
            )
            .mt(px(6.))
            .into_any_element(),
        ];
        let id = self.prov_editing.clone().unwrap_or_default();
        for h in &self.keys.saved_headers {
            let (name, tag) = (header_name(&id, h), format!("header-delete-{h}"));
            out.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(small(h.clone(), t::TEXT_STRONG))
                    .child(small(DOTS, t::TEXT_STRONG).flex_1().min_w(px(0.)))
                    .child(
                        btn(tag.clone(), "Delete value", false)
                            .debug_selector(move || tag.clone())
                            .tab_index(0)
                            .focus_visible(ring)
                            .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                this.delete_key(Slot::Header, name.clone(), w, cx)
                            })),
                    )
                    .into_any_element(),
            );
        }
        out.push(Input::new(&self.prov_header_name).into_any_element());
        out.push(self.key_field(Slot::Header, None, cx));
        out
    }

    /// Anthropic and OpenAI: a key, at the official address.
    pub(super) fn builtin_cards(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![];
        for (i, (id, title, protocol)) in BUILTIN.into_iter().enumerate() {
            let slot = Slot::Builtin(i);
            let entry = m.prov_entries.iter().find(|e| e.id == id);
            let saved = entry
                .filter(|e| e.saved.as_ref().is_some_and(|s| s.bound))
                .map(|_| api_key_name(id));
            let revealable = saved.clone().filter(|_| !m.providers_in_wsl());
            let has_ref = entry.is_some_and(|e| e.key == reference(&api_key_name(id)));
            let (state, color) = key_state(m, id, entry);
            let mut buttons = div().flex().gap(px(8.)).child(
                btn(
                    format!("key-save-{id}"),
                    if has_ref { "Replace key" } else { "Save key" },
                    true,
                )
                .debug_selector(move || format!("key-save-{id}"))
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, w, cx| this.save_builtin(i, w, cx)),
                ),
            );
            if has_ref {
                buttons = buttons.child(
                    btn(format!("key-delete-{id}"), "Delete key", false).on_click(cx.listener(
                        move |this, _: &ClickEvent, w, cx| {
                            this.delete_key(slot, api_key_name(id), w, cx)
                        },
                    )),
                );
            }
            if entry.is_some() && !m.providers_in_wsl() {
                buttons = buttons.child(
                    btn(format!("prov-test-{id}"), "Test connection", false).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.prov_test(id, cx)),
                    ),
                );
            }
            let mut c = card()
                .p(px(12.))
                .gap(px(6.))
                .mt(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(small(title, t::TEXT_STRONG))
                        .child(badge(protocol.as_str(), t::MUTED))
                        .child(
                            small(
                                format!(
                                    "Official address {}",
                                    synthesis_config::vendor_base_url(protocol)
                                ),
                                t::MUTED,
                            )
                            .flex_1()
                            .min_w(px(0.)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .children(saved.as_ref().map(|_| small(DOTS, t::TEXT_STRONG)))
                        .child(small(format!("key: {state}"), color)),
                )
                .child(self.key_field(slot, revealable, cx))
                .child(buttons)
                .children(self.import_row(m, id, cx))
                .children(self.test_lines(m, id, cx));
            if let Some((_, e)) = self.keys.builtin_error.as_ref().filter(|(n, _)| *n == i) {
                c = c.child(small(e.clone(), t::ERROR));
            }
            out.push(c.into_any_element());
        }
        out
    }

    /// Asked before a key goes into a file: never a silent fallback.
    pub(super) fn consent_dialog(&self, avail: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (why, _) = self.keys.consent.as_ref()?;
        Some(
            overlay(
                "key-consent",
                avail,
                "Save the key unencrypted?".into(),
                div().text_color(hsla(t::WARN)).child(format!(
                    "No secure storage is available on this computer ({why}). Save the key unencrypted in your Synthesis folder? Programs running as you can read it."
                )),
                vec![
                    btn("key-consent-no", "Cancel", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.keys.consent = None;
                            cx.notify();
                        },
                    )),
                    btn("key-consent-yes", "Save unencrypted", true)
                        .debug_selector(|| "key-consent-yes".to_string())
                        .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                            match this.keys.consent.take() {
                                Some((_, Waiting::Save(save))) => {
                                    this.store_key(save, true, w, cx)
                                }
                                Some((_, Waiting::Import { id, hash })) => {
                                    this.import_key(id, hash, true, cx)
                                }
                                None => {}
                            }
                        })),
                ],
            )
            .into_any_element(),
        )
    }
}
