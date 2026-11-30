//! The model choices of the Models & providers section (docs/specs/settings-ui.md 5, slice 3):
//! default and small model with a picker, output limit, aliases, profiles, the fallback chain and
//! the price table. `model` writes; this file holds the inputs and paints.

use std::collections::HashSet;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use synthesis_app::model_cfg::{Edit, MAX_FALLBACK, Models};
use synthesis_cli_ui_render::theme as t;

use super::model::{Model, Outcome, PRICE_KEYS, PRICING};
use super::{SettingsView, btn, ring, small};
use crate::theme::hsla;

/// An input of the section.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Field {
    Default,
    Small,
    MaxTokens,
    Reprobe,
    Fallback,
    AliasName,
    AliasTarget,
    ProfileName,
    ProfileModels,
    PriceModel,
    PriceIn,
    PriceOut,
    PriceCacheRead,
    PriceCacheWrite,
}

const BOXES: [(Field, &str); 14] = [
    (Field::Default, "provider/model"),
    (Field::Small, "provider/model"),
    (Field::MaxTokens, "32000"),
    (Field::Reprobe, "5"),
    (Field::Fallback, "provider/model"),
    (Field::AliasName, "alias, for example sonnet"),
    (Field::AliasTarget, "provider/model"),
    (Field::ProfileName, "profile name"),
    (Field::ProfileModels, "provider/model, provider/model"),
    (Field::PriceModel, "provider/model"),
    (Field::PriceIn, "input"),
    (Field::PriceOut, "output"),
    (Field::PriceCacheRead, "cache read"),
    (Field::PriceCacheWrite, "cache write"),
];

/// The boxes that hold one saved value: Enter or leaving writes it.
const SINGLE: [Field; 4] = [
    Field::Default,
    Field::Small,
    Field::MaxTokens,
    Field::Reprobe,
];

const PRICES: [Field; 4] = [
    Field::PriceIn,
    Field::PriceOut,
    Field::PriceCacheRead,
    Field::PriceCacheWrite,
];

/// Most suggestions a picker shows.
const SUGGESTIONS: usize = 12;

pub(super) struct ModelsUi {
    inputs: Vec<Entity<InputState>>,
    /// The picker that is open.
    picking: Option<Field>,
    pub error: Option<String>,
    _subs: Vec<Subscription>,
}

fn saved(m: &Models, b: Field) -> String {
    let n = |v: Option<u64>| v.map(|n| n.to_string()).unwrap_or_default();
    match b {
        Field::Default => m.model.clone().unwrap_or_default(),
        Field::Small => m.small_model.clone().unwrap_or_default(),
        Field::MaxTokens => n(m.max_tokens),
        Field::Reprobe => n(m.reprobe_minutes),
        _ => String::new(),
    }
}

impl ModelsUi {
    pub fn new(m: Option<&Model>, window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let mut subs = vec![];
        let inputs = BOXES
            .map(|(b, placeholder)| {
                let value = m
                    .and_then(|m| m.models.as_ref().ok())
                    .map(|v| saved(v, b))
                    .unwrap_or_default();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                });
                subs.push(cx.subscribe_in(
                    &input,
                    window,
                    move |this, _, ev: &InputEvent, window, cx| match ev {
                        InputEvent::PressEnter { .. } | InputEvent::Blur if SINGLE.contains(&b) => {
                            this.commit_model(b, window, cx)
                        }
                        // the open picker follows what is typed
                        InputEvent::Change if this.models.picking == Some(b) => cx.notify(),
                        _ => {}
                    },
                ));
                input
            })
            .into();
        ModelsUi {
            inputs,
            picking: None,
            error: None,
            _subs: subs,
        }
    }

    pub fn input(&self, b: Field) -> &Entity<InputState> {
        // the boxes are built in the order of `BOXES`
        let i = BOXES.iter().position(|(x, _)| *x == b).unwrap_or(0);
        &self.inputs[i]
    }
}

impl SettingsView {
    fn text_of(&self, b: Field, cx: &gpui::App) -> String {
        self.models.input(b).read(cx).value().to_string()
    }

    fn set_text(&mut self, b: Field, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.models
            .input(b)
            .update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
    }

    #[cfg(test)]
    pub(super) fn set_text_for_test(
        &mut self,
        b: Field,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_text(b, text, window, cx);
    }

    /// The single-value boxes show what the file holds.
    pub(super) fn show_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(v)) = self.model.as_ref().map(|m| m.models.clone()) else {
            return;
        };
        for b in SINGLE {
            self.set_text(b, &saved(&v, b), window, cx);
        }
    }

    /// Applies an edit; `true` when it was written.
    pub(super) fn edit_models(&mut self, e: Edit, cx: &mut Context<Self>) -> bool {
        let Some(m) = &mut self.model else {
            return false;
        };
        let r = m.edit_models(&e);
        self.notice = None;
        self.models.error = r.clone().err();
        cx.notify();
        r.is_ok()
    }

    /// A single-value box was left: writes it when it differs from the file.
    pub(super) fn commit_model(&mut self, b: Field, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(v)) = self.model.as_ref().map(|m| m.models.clone()) else {
            return;
        };
        let text = self.text_of(b, cx).trim().to_string();
        if text == saved(&v, b) {
            return;
        }
        let e = match b {
            Field::Default => Edit::Model(text),
            Field::Small => Edit::SmallModel(text),
            Field::MaxTokens => Edit::MaxTokens(text),
            Field::Reprobe => Edit::Reprobe(text),
            _ => return,
        };
        // a refused text stays in the box, next to its error
        if self.edit_models(e, cx) {
            self.show_models(window, cx);
        }
    }

    /// An "Add" button: writes what its boxes hold and empties them.
    fn add_model(&mut self, boxes: &[Field], window: &mut Window, cx: &mut Context<Self>) {
        let text: Vec<String> = boxes.iter().map(|&b| self.text_of(b, cx)).collect();
        let e = match (boxes.first(), text.as_slice()) {
            (Some(Field::Fallback), [m]) => Edit::AddFallback(m.clone()),
            (Some(Field::AliasName), [a, m]) => Edit::Alias(a.clone(), m.clone()),
            (Some(Field::ProfileName), [p, m]) => Edit::Profile(p.clone(), m.clone()),
            _ => return,
        };
        if self.edit_models(e, cx) {
            self.models.picking = None;
            for &b in boxes {
                self.set_text(b, "", window, cx);
            }
        }
    }

    /// Adds or removes a price row; the write waits for the confirmation.
    fn price(&mut self, model: String, remove: bool, cx: &mut Context<Self>) {
        let typed = PRICES.map(|b| self.text_of(b, cx));
        let Some(m) = &mut self.model else { return };
        if model.trim().is_empty() {
            self.models.error = Some("price: name the model (provider/model)".into());
        } else if m.set_price(&model, (!remove).then_some(typed)) == Outcome::Rejected {
            self.models.error = m.errors.get(PRICING).cloned();
        } else {
            self.models.error = None;
        }
        cx.notify();
    }

    /// The price boxes empty once their row is written.
    pub(super) fn price_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for b in PRICES.into_iter().chain([Field::PriceModel]) {
            self.set_text(b, "", window, cx);
        }
        self.models.picking = None;
    }

    /// A model box with its picker: free text, or a click on a known model.
    fn picker(&self, m: &Model, b: Field, cx: &mut Context<Self>) -> AnyElement {
        let open = self.models.picking == Some(b);
        let tag = format!("{b:?}");
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .flex_1()
            .min_w(px(0.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(Input::new(self.models.input(b))),
                    )
                    .when(!m.known_models.is_empty(), |d| {
                        d.child(
                            btn(
                                format!("pick-{tag}"),
                                if open { "Close" } else { "Choose" },
                                false,
                            )
                            .debug_selector({
                                let tag = tag.clone();
                                move || format!("pick-{tag}")
                            })
                            .tab_index(0)
                            .focus_visible(ring)
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.models.picking =
                                        (this.models.picking != Some(b)).then_some(b);
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            );
        if open {
            let typed = self.text_of(b, cx);
            // the last model of a comma list is the one being typed
            let q = typed.rsplit(',').next().unwrap_or("").trim().to_lowercase();
            let current: HashSet<&str> = typed.split(',').map(str::trim).collect();
            // a box that already holds a whole model offers all of them
            let all = m.known_models.iter().any(|k| k.to_lowercase() == q);
            let found: Vec<&String> = m
                .known_models
                .iter()
                .filter(|k| all || k.to_lowercase().contains(&q))
                .filter(|k| !current.contains(k.as_str()))
                .collect();
            let more = found.len().saturating_sub(SUGGESTIONS);
            let mut list = div().flex().flex_wrap().gap(px(6.));
            for (i, k) in found.into_iter().take(SUGGESTIONS).enumerate() {
                let k = k.clone();
                list = list.child(
                    btn(format!("opt-{tag}-{i}"), &k, false)
                        .debug_selector({
                            let tag = tag.clone();
                            move || format!("opt-{tag}-{i}")
                        })
                        .tab_index(0)
                        .focus_visible(ring)
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let text = match b {
                                Field::ProfileModels => {
                                    let typed = this.text_of(b, cx);
                                    let kept = typed.rfind(',').map_or("", |i| &typed[..=i]);
                                    format!("{kept} {k}").trim().to_string()
                                }
                                _ => k.clone(),
                            };
                            this.set_text(b, &text, w, cx);
                            this.models.picking = None;
                            this.commit_model(b, w, cx);
                            cx.notify();
                        })),
                );
            }
            col = col.child(list);
            if more > 0 {
                col = col.child(small(format!("{more} more: type to narrow"), t::MUTED));
            }
        }
        col.into_any_element()
    }

    /// The cards of the section, with their headings.
    pub(super) fn models_blocks(
        &self,
        m: &Model,
        cx: &mut Context<Self>,
    ) -> Vec<(&'static str, Vec<AnyElement>)> {
        let v = match &m.models {
            Ok(v) => v,
            Err(e) => {
                return vec![(
                    "Models",
                    vec![small(e.clone(), t::MUTED).into_any_element()],
                )];
            }
        };
        let label = |text: &str| {
            small(text.to_string(), t::MUTED)
                .mt(px(6.))
                .into_any_element()
        };
        let note = |text: String, c: t::Rgb| small(text, c).into_any_element();
        let row = |text: String, buttons: Vec<gpui::Stateful<gpui::Div>>| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(2.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(12.))
                        .text_color(hsla(t::TEXT_STRONG))
                        .child(text),
                )
                .children(buttons)
                .into_any_element()
        };
        let button = |id: String, label: &str| {
            let selector = id.clone();
            btn(id, label, false)
                .debug_selector(move || selector.clone())
                .tab_index(0)
                .focus_visible(ring)
        };
        let add = |id: &'static str, boxes: &'static [Field], cx: &mut Context<Self>| {
            button(id.to_string(), "Add").on_click(
                cx.listener(move |this, _: &ClickEvent, w, cx| this.add_model(boxes, w, cx)),
            )
        };
        let env = |var: &str| {
            m.cfg
                .env
                .get_nonempty(var)
                .map(|_| note(format!("overridden by {var} in the environment"), t::WARN))
        };
        let error = self.models.error.as_ref().map(|e| {
            small(e.clone(), t::ERROR)
                .debug_selector(|| "models-error".to_string())
                .into_any_element()
        });

        let mut defaults: Vec<AnyElement> = vec![];
        defaults.extend(error);
        defaults.push(label("Default model of new sessions"));
        defaults.push(self.picker(m, Field::Default, cx));
        if let Some(chosen) = &v.state_model {
            defaults.push(row(
                format!("The model chosen with /model, {chosen}, is used instead."),
                vec![
                    button("use-default-model".into(), "Use this default").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            if let Some(m) = &mut this.model {
                                this.models.error = m.use_default_model().err();
                            }
                            cx.notify();
                        },
                    )),
                ],
            ));
        }
        defaults.extend(env("SYNT_MODEL"));
        defaults.push(label("Small model (summaries and other side calls)"));
        defaults.push(self.picker(m, Field::Small, cx));
        defaults.extend(env("SYNT_SMALL_MODEL"));
        defaults.push(label("Most output tokens per reply (empty: 32000)"));
        defaults.push(Input::new(self.models.input(Field::MaxTokens)).into_any_element());
        defaults.push(note(
            "A model or number is saved when you press Enter or leave its box.".into(),
            t::MUTED,
        ));

        let mut aliases: Vec<AnyElement> = vec![];
        if v.aliases.is_empty() {
            aliases.push(note("None.".into(), t::MUTED));
        }
        for (i, (a, target)) in v.aliases.iter().enumerate() {
            let name = a.clone();
            aliases.push(row(
                format!("{a} \u{2192} {target}"),
                vec![
                    button(format!("alias-rm-{i}"), "Remove").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.edit_models(Edit::RemoveAlias(name.clone()), cx);
                        },
                    )),
                ],
            ));
            let var = format!("SYNT_DEFAULT_{}_MODEL", a.to_uppercase());
            aliases.extend(env(&var));
        }
        aliases.push(label("Add or replace an alias"));
        aliases.push(Input::new(self.models.input(Field::AliasName)).into_any_element());
        aliases.push(self.picker(m, Field::AliasTarget, cx));
        aliases.push(
            div()
                .flex()
                .child(add(
                    "alias-add",
                    &[Field::AliasName, Field::AliasTarget],
                    cx,
                ))
                .into_any_element(),
        );

        let mut profiles: Vec<AnyElement> = vec![note(
            "Named lists of models kept in synt.json. This version of Synthesis does not read them when it picks a model.".into(),
            t::MUTED,
        )];
        for (i, (p, models)) in v.profiles.iter().enumerate() {
            let name = p.clone();
            profiles.push(row(
                format!("{p}: {}", models.join(", ")),
                vec![
                    button(format!("profile-rm-{i}"), "Remove").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.edit_models(Edit::RemoveProfile(name.clone()), cx);
                        },
                    )),
                ],
            ));
        }
        profiles.push(label("Add or replace a profile"));
        profiles.push(Input::new(self.models.input(Field::ProfileName)).into_any_element());
        profiles.push(self.picker(m, Field::ProfileModels, cx));
        profiles.push(
            div()
                .flex()
                .child(add(
                    "profile-add",
                    &[Field::ProfileName, Field::ProfileModels],
                    cx,
                ))
                .into_any_element(),
        );

        let mut fallback: Vec<AnyElement> = vec![note(
            format!(
                "Tried in this order when the model of a session fails before it answers (at most {MAX_FALLBACK})."
            ),
            t::MUTED,
        )];
        for (i, model) in v.fallback.iter().enumerate() {
            let mut buttons = vec![];
            if i > 0 {
                buttons.push(
                    button(format!("fallback-up-{i}"), "Up").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.edit_models(Edit::RaiseFallback(i), cx);
                        },
                    )),
                );
            }
            buttons.push(
                button(format!("fallback-rm-{i}"), "Remove").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.edit_models(Edit::RemoveFallback(i), cx);
                    },
                )),
            );
            fallback.push(row(format!("{}. {model}", i + 1), buttons));
        }
        if v.fallback.len() < MAX_FALLBACK {
            fallback.push(self.picker(m, Field::Fallback, cx));
            fallback.push(
                div()
                    .flex()
                    .child(add("fallback-add", &[Field::Fallback], cx))
                    .into_any_element(),
            );
        }
        fallback.push(label(
            "Minutes before the first model is tried again (empty: 5)",
        ));
        fallback.push(Input::new(self.models.input(Field::Reprobe)).into_any_element());

        let mut prices: Vec<AnyElement> = vec![note(
            "USD per million tokens. A model with no row uses the built-in price, if there is one. Saving a row asks first.".into(),
            t::MUTED,
        )];
        for (i, (model, p)) in m.prices().iter().enumerate() {
            let [input, output, read, write] =
                PRICE_KEYS.map(|k| p.get(k).map_or_else(|| "-".into(), ToString::to_string));
            let name = model.clone();
            prices.push(row(
                format!(
                    "{}: in {input}, out {output}, cache read {read}, cache write {write}",
                    synthesis_harness::sanitize_for_display(model)
                ),
                vec![
                    button(format!("price-rm-{i}"), "Remove").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| this.price(name.clone(), true, cx),
                    )),
                ],
            ));
        }
        prices.push(label("Add or replace a row: model, then input, output, cache read, cache write (the cache prices are optional)"));
        prices.push(self.picker(m, Field::PriceModel, cx));
        let mut four = div().flex().gap(px(8.));
        for b in PRICES {
            four = four.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(Input::new(self.models.input(b))),
            );
        }
        prices.push(four.into_any_element());
        prices.push(
            div()
                .flex()
                .child(
                    button("price-add".into(), "Save price").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            let model = this.text_of(Field::PriceModel, cx);
                            this.price(model, false, cx);
                        },
                    )),
                )
                .into_any_element(),
        );

        vec![
            ("Default models", defaults),
            ("Aliases", aliases),
            ("Fallback chain", fallback),
            ("Profiles", profiles),
            ("Model prices", prices),
        ]
    }
}
