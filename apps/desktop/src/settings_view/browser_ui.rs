//! The Browser section's editors (docs/specs/settings-ui.md, slice 7): saved logins, profiles and
//! pre-approvals. A login is written as a reference; a pasted value goes to the key store after the
//! person agreed to where it may be typed, and is never shown again.

use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use serde_json::Value;
use synthesis_cli_ui_render::theme as t;
use synthesis_config::secrets::{SecretText, Secrets, SetError, browser_name, reference};
use synthesis_harness::sanitize_for_display as san;
use synthesis_settings_ui::{Approval, Compound, LoginForm, Origin};

use super::SettingsView;
use super::editors_ui::{
    anchor, area, button, choices, entry_row, label, line, note, set_area, set_line,
};
use super::model::{Model, Outcome};

const WSL: &str = "The engine runs in WSL: it keeps browser logins in its own files and key store. They are not edited here.";
const FIELDS: [&str; 4] = ["any", "password", "username", "totp"];

pub(super) struct BrowserEditors {
    pub name: Entity<InputState>,
    pub origins: Entity<TextareaState>,
    pub field: &'static str,
    /// Masked.
    pub value: Entity<InputState>,
    pub reference: Entity<InputState>,
    /// The login being edited, as it was read.
    pub login: Option<(String, Value)>,
    pub profile: Entity<InputState>,
    pub domains: Entity<TextareaState>,
    pub profile_old: Option<(String, Value)>,
    /// The open question asks to save the value in an unencrypted file.
    pub allow_file: bool,
    busy: bool,
}

fn masked(window: &mut Window, cx: &mut Context<SettingsView>) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Paste the value")
            .masked(true)
    })
}

impl BrowserEditors {
    pub fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        BrowserEditors {
            name: line("acme", window, cx),
            origins: area("https://app.acme.com, one per line", window, cx),
            field: FIELDS[0],
            value: masked(window, cx),
            reference: line("{env:SYNT_ACME_PASSWORD} or {file:/path}", window, cx),
            login: None,
            profile: line("acme", window, cx),
            domains: area("extra domains, one per line", window, cx),
            profile_old: None,
            allow_file: false,
            busy: false,
        }
    }

    /// The section was left: no pasted value stays.
    pub fn wipe(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.value = masked(window, cx);
        self.allow_file = false;
    }
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect()
}

/// `synt.browser.<key>` of the user file: the loader reads it from nowhere else.
fn user(m: &Model, key: &str) -> Value {
    m.store
        .layers(&["synt", "browser", key])
        .into_iter()
        .find(|(o, _)| *o == Origin::User)
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

/// Profiles a person logged in to on this computer.
fn on_disk(m: &Model) -> Vec<String> {
    use synthesis_browser::profile::{META_FILE, profiles_root};
    let mut all: Vec<String> = std::fs::read_dir(profiles_root(m.home()))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().join(META_FILE).is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    all.sort();
    all
}

impl SettingsView {
    fn login_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let b = &mut self.editors.browser;
        b.login = None;
        b.field = FIELDS[0];
        b.wipe(window, cx);
        let (name, origins, reference) = (b.name.clone(), b.origins.clone(), b.reference.clone());
        set_line(&name, "", window, cx);
        set_line(&reference, "", window, cx);
        set_area(&origins, "", window, cx);
    }

    fn login_edit(&mut self, name: String, v: Value, window: &mut Window, cx: &mut Context<Self>) {
        self.login_clear(window, cx);
        let b = &mut self.editors.browser;
        b.field = FIELDS
            .into_iter()
            .find(|f| v["field_kind"] == *f)
            .unwrap_or(FIELDS[0]);
        let source = v["source"].as_str().unwrap_or_default();
        // a saved value is kept by leaving both boxes empty
        let typed = if source.starts_with("{secret:") {
            ""
        } else {
            source
        }
        .to_string();
        let (n, o, r) = (b.name.clone(), b.origins.clone(), b.reference.clone());
        b.login = Some((name.clone(), v.clone()));
        set_line(&n, &name, window, cx);
        set_line(&r, &typed, window, cx);
        set_area(&o, &texts(&v["origins"]).join("\n"), window, cx);
        cx.notify();
    }

    pub(super) fn login_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let b = &self.editors.browser;
        let value = SecretText::new(b.value.read(cx).value().to_string());
        let pasted = !value.expose().is_empty();
        let form = LoginForm {
            name: b.name.read(cx).value().trim().to_string(),
            origins: b.origins.read(cx).value().to_string(),
            field: if b.field == "any" { "" } else { b.field }.into(),
            reference: b.reference.read(cx).value().to_string(),
        };
        let old = b.login.clone();
        let Some(m) = &mut self.model else { return };
        let refused = m.mcp_target().err().map(|_| WSL.to_string()).or_else(|| {
            // said before the question: the store would refuse it after
            (pasted && value.expose().trim().chars().count() < 8).then(|| {
                "a value shorter than 8 characters cannot be masked in a session; use an {env:...} reference".to_string()
            })
        });
        if let Some(why) = refused {
            m.errors.insert("synt.browser.secrets".into(), why);
            cx.notify();
            return;
        }
        let c = Compound::Login {
            old,
            new: Some(form),
            pasted,
        };
        self.ask_compound(c, window, cx);
    }

    /// The person agreed to `c`: the pasted value is saved, then the reference is written.
    pub(super) fn login_store(&mut self, c: Compound, window: &mut Window, cx: &mut Context<Self>) {
        let b = &self.editors.browser;
        if b.busy {
            return;
        }
        let value = SecretText::new(b.value.read(cx).value().to_string());
        let allow_file = b.allow_file;
        let (Some((name, bind)), Some(m)) = (c.saved_binding(), &mut self.model) else {
            return;
        };
        // checked again before the store is touched: the file may have changed under the question
        if let Err(why) = m.still_asked(&c) {
            m.pending = None;
            m.errors.insert("synt.browser.secrets".into(), why);
            cx.notify();
            return;
        }
        let Ok((_, secrets)) = m.mcp_target() else {
            return;
        };
        self.editors.browser.busy = true;
        let (store, stored) = (secrets.clone(), name.clone());
        // off the UI thread: the system may ask to unlock its store
        let job = cx.background_executor().spawn(async move {
            let had = store.entry(&stored).is_some();
            (had, store.set(&stored, &value, &bind, allow_file))
        });
        cx.spawn_in(window, async move |this, cx| {
            let (had, r) = job.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.editors.browser.busy = false;
                let Some(m) = &mut v.model else { return };
                // a question that was closed meanwhile writes nothing
                let open = m.pending.as_ref().is_some_and(
                    |p| matches!(&p.action, super::model::Action::Compound(x) if **x == c),
                );
                if !open {
                    if r.is_ok() {
                        v.login_unwritten(&secrets, &name, had, cx);
                    }
                    return;
                }
                match r {
                    Ok(_) => {
                        v.editors.browser.allow_file = false;
                        if m.confirm() == Outcome::Saved {
                            v.compound_saved(&c, window, cx);
                        } else {
                            v.login_unwritten(&secrets, &name, had, cx);
                        }
                    }
                    Err(SetError::NoSecureStore(why)) => {
                        v.editors.browser.allow_file = true;
                        if let Some(p) = &mut m.pending {
                            p.reason = format!("No secure storage is available on this computer ({why}). Save the value unencrypted in your Synthesis folder? Programs running as you can read it");
                        }
                    }
                    Err(e) => {
                        m.pending = None;
                        m.errors
                            .insert("synt.browser.secrets".into(), e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The value reached the store but the settings were not written: a new one is deleted, a
    /// replaced one is said.
    fn login_unwritten(
        &mut self,
        secrets: &Secrets,
        name: &str,
        had: bool,
        cx: &mut Context<Self>,
    ) {
        if had {
            self.notice = None;
            if let Some(m) = &mut self.model {
                m.errors.insert(
                    "synt.browser.secrets".into(),
                    format!("{name}: its saved value WAS replaced but the settings were not changed; save the login again"),
                );
            }
            cx.notify();
            return;
        }
        let (secrets, name) = (secrets.clone(), name.to_string());
        let job = cx
            .background_executor()
            .spawn(async move { secrets.delete(&name) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = job.await {
                let _ = this.update(cx, |v: &mut Self, cx| {
                    if let Some(m) = &mut v.model {
                        m.errors.insert(
                            "synt.browser.secrets".into(),
                            format!(
                                "a value was saved but not used, and could not be deleted: {e}"
                            ),
                        );
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// A value no login refers to any more is deleted from the store.
    pub(super) fn login_saved(
        &mut self,
        c: &Compound,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Compound::Login {
            old: Some((name, old)),
            new,
            pasted: false,
        } = c
        {
            let saved = reference(&browser_name(name));
            let kept = new
                .as_ref()
                .is_some_and(|f| matches!(f.reference.trim(), "") || f.reference.trim() == saved);
            if old["source"] == saved.as_str()
                && !kept
                && let Some(m) = &self.model
                && let Ok((_, secrets)) = m.mcp_target()
            {
                let name = browser_name(name);
                let job = cx
                    .background_executor()
                    .spawn(async move { secrets.delete(&name) });
                cx.spawn(async move |this, cx| {
                    if let Err(e) = job.await {
                        let _ = this.update(cx, |v: &mut Self, cx| {
                            v.notice = Some(format!("The saved value was not deleted: {e}"));
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        }
        self.login_clear(window, cx);
    }

    pub(super) fn profile_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let b = &mut self.editors.browser;
        b.profile_old = None;
        let (n, d) = (b.profile.clone(), b.domains.clone());
        set_line(&n, "", window, cx);
        set_area(&d, "", window, cx);
    }

    pub(super) fn profile_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let b = &self.editors.browser;
        let name = b.profile.read(cx).value().trim().to_string();
        let old = match &b.profile_old {
            Some((n, v)) if *n == name => Some(v.clone()),
            _ => None,
        };
        let c = Compound::Profile {
            name,
            old,
            domains: Some(b.domains.read(cx).value().to_string()),
        };
        self.ask_compound(c, window, cx);
    }

    /// "Pre-approve" or "Ask again" for one use.
    fn approval_button(
        &self,
        id: String,
        what: Approval,
        on: bool,
        text: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let words = if on {
            format!("Ask again{text}")
        } else {
            format!("Pre-approve{text}")
        };
        button(id, &words, false).on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
            let c = Compound::Approve {
                what: what.clone(),
                add: !on,
            };
            this.ask_compound(c, w, cx)
        }))
    }

    pub(super) fn logins_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        const KEY: &str = "synt.browser.secrets";
        let mut out = vec![
            anchor(&[KEY]),
            note(
                "The agent names a login; Synthesis types its value into the pages listed here. The value is never shown or sent to a model.",
                t::MUTED,
            ),
        ];
        if m.providers_in_wsl() {
            out.push(note(WSL, t::WARN));
            return out;
        }
        let approved = user(m, "approved");
        let logins = user(m, "secrets");
        let mut n = 0;
        for (name, v) in logins.as_object().into_iter().flatten() {
            let source = v["source"].as_str().unwrap_or_default();
            let origins = texts(&v["origins"]);
            let mut lines = vec![san(name)];
            lines.push(san(&format!("typed into: {}", origins.join(", "))));
            if let Some(k) = v["field_kind"].as_str() {
                lines.push(san(&format!("only into a {k} field")));
            }
            lines.push(if source == reference(&browser_name(name)) {
                m.saved_login_state(name, v)
            } else {
                san(&format!("value read from {source}"))
            });
            let (a, b, old) = (name.clone(), v.clone(), (name.clone(), v.clone()));
            let buttons = vec![
                button(format!("login-edit-{n}"), "Edit", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, w, cx| this.login_edit(a.clone(), b.clone(), w, cx),
                )),
                button(format!("login-rm-{n}"), "Remove", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, w, cx| {
                        let c = Compound::Login {
                            old: Some(old.clone()),
                            new: None,
                            pasted: false,
                        };
                        this.ask_compound(c, w, cx)
                    },
                )),
            ];
            out.push(entry_row(lines, None, buttons));
            let mut row = div().flex().flex_wrap().gap(px(4.));
            for (i, origin) in origins.iter().enumerate() {
                let on = approved["secrets"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|x| x["secret"] == name.as_str() && x["origin"] == origin.as_str())
                });
                let what = Approval::Secret {
                    secret: name.clone(),
                    origin: origin.clone(),
                };
                let text = san(&format!(" {origin}"));
                row = row.child(self.approval_button(
                    format!("login-approve-{n}-{i}"),
                    what,
                    on,
                    &text,
                    cx,
                ));
            }
            out.push(row.into_any_element());
            n += 1;
        }
        if n == 0 {
            out.push(note("No saved logins.", t::MUTED));
        }
        let b = &self.editors.browser;
        out.push(label(match &b.login {
            Some(_) => "Edit login (the name stays)",
            None => "Add a login",
        }));
        out.push(label("Name"));
        out.push(Input::new(&b.name).into_any_element());
        out.push(label(
            "Addresses it may be typed into (https; http only on localhost)",
        ));
        out.push(Textarea::new(&b.origins).into_any_element());
        out.push(label("Field"));
        out.push(choices(
            "login-field",
            &FIELDS,
            |f| f == b.field,
            |this, f, _, _| this.editors.browser.field = f,
            cx,
        ));
        out.push(label("Value: paste it (saved on this computer)"));
        out.push(Input::new(&b.value).into_any_element());
        out.push(label(
            "or a reference (leave both empty to keep a saved value)",
        ));
        out.push(Input::new(&b.reference).into_any_element());
        out.extend(self.error_of(m, KEY));
        let mut actions = div().flex().gap(px(8.)).mt(px(6.)).child(
            button("login-save", "Save login", true)
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.login_save(w, cx))),
        );
        if b.login.is_some() {
            actions = actions.child(button("login-cancel", "Cancel edit", false).on_click(
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.login_clear(w, cx);
                    cx.notify();
                }),
            ));
        }
        out.push(actions.into_any_element());
        out
    }

    pub(super) fn profiles_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![
            anchor(&["synt.browser.profiles", "synt.browser.approved"]),
            note(
                "A profile is a signed-in browser. The agent asks before using one unless it is pre-approved.",
                t::MUTED,
            ),
        ];
        if m.providers_in_wsl() {
            out.push(note(WSL, t::WARN));
            return out;
        }
        let profiles = user(m, "profiles");
        let approved = texts(&user(m, "approved")["profiles"]);
        let mut names: Vec<String> = on_disk(m);
        names.extend(
            profiles
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k.clone()),
        );
        // an approval of a profile that is gone can still be taken back
        names.extend(approved.iter().cloned());
        names.sort();
        names.dedup();
        for (n, name) in names.iter().enumerate() {
            let entry = profiles.get(name).cloned();
            let domains = entry
                .as_ref()
                .map(|e| texts(&e["allow_domains"]))
                .unwrap_or_default();
            let mut lines = vec![san(name)];
            if !domains.is_empty() {
                lines.push(san(&format!("extra domains: {}", domains.join(", "))));
            }
            let on = approved.contains(name);
            if on {
                lines.push("pre-approved".into());
            }
            let mut buttons = vec![self.approval_button(
                format!("profile-approve-{n}"),
                Approval::Profile(name.clone()),
                on,
                "",
                cx,
            )];
            let (a, e) = (name.clone(), entry.clone());
            buttons.push(
                button(format!("profile-edit-{n}"), "Domains", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, w, cx| {
                        let b = &mut this.editors.browser;
                        b.profile_old = e.clone().map(|e| (a.clone(), e));
                        let (name, domains) = (b.profile.clone(), b.domains.clone());
                        set_line(&name, &a, w, cx);
                        let text = e
                            .as_ref()
                            .map(|e| texts(&e["allow_domains"]).join("\n"))
                            .unwrap_or_default();
                        set_area(&domains, &text, w, cx);
                        cx.notify();
                    },
                )),
            );
            if let Some(old) = entry {
                let a = name.clone();
                buttons.push(
                    button(format!("profile-rm-{n}"), "Remove domains", false).on_click(
                        cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let c = Compound::Profile {
                                name: a.clone(),
                                old: Some(old.clone()),
                                domains: None,
                            };
                            this.ask_compound(c, w, cx)
                        }),
                    ),
                );
            }
            out.push(entry_row(lines, None, buttons));
        }
        if names.is_empty() {
            out.push(note("No profiles yet.", t::MUTED));
        }
        let b = &self.editors.browser;
        out.push(label("Profile name"));
        out.push(Input::new(&b.profile).into_any_element());
        out.push(label("Extra domains it may open"));
        out.push(Textarea::new(&b.domains).into_any_element());
        out.extend(self.error_of(m, "synt.browser.profiles"));
        out.extend(self.error_of(m, "synt.browser.approved"));
        out.push(
            div()
                .flex()
                .mt(px(6.))
                .child(
                    button("profile-save", "Save profile", true).on_click(
                        cx.listener(|this, _: &ClickEvent, w, cx| this.profile_save(w, cx)),
                    ),
                )
                .into_any_element(),
        );
        out
    }
}
