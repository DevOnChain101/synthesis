//! Needs you: one row per decision and per waiting contract in the server's order (highest tier first), and one per
//! session that asks for a tool. With an older orchestrator, one row per outcome, oldest first. The row: status glyph,
//! title, detail, age, expiry, what it blocks, the risk chip and Review (Open for a session). Review opens the
//! decision card in place of the row. Below: "Lapsed" and "Answered, recorded", collapsed.

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    Styled as _, div, px,
};

use super::data::{Model, NeedRow};
use super::{HomeView, RowSpec, row, section};
use crate::approvals::Kind;
use crate::superagent::chat::asks::real;
use crate::superagent::kit::{self, ButtonKind, Status};
use crate::superagent::tokens as t;
use synthesis_view::outcomes::Tier;

impl HomeView {
    pub(super) fn needs(&self, m: &Model, cx: &mut Context<Self>) -> AnyElement {
        let open = self.open.as_ref();
        let limit = if self.show_all || open.is_some() {
            m.needs.len()
        } else {
            super::FIRST
        };
        // the one row the open card belongs to
        let opened = open.and_then(|o| {
            m.needs.iter().position(|r| {
                r.key == o.outcome
                    && o.decision
                        .as_ref()
                        .is_none_or(|d| r.decision.as_ref() == Some(d))
            })
        });
        // a row that must be confirmed is never folded away
        let mut rows: Vec<AnyElement> = m
            .needs
            .iter()
            .enumerate()
            .filter(|(i, r)| *i < limit || r.tier == Some(Tier::T3))
            .map(|(i, r)| {
                let row = match open.filter(|_| opened == Some(i)) {
                    Some(o) if o.popup.is_some() => self.card(o, r, cx),
                    o => self.need_row(i, r, o.is_some(), cx),
                };
                self.place(i, row, cx)
            })
            .collect();
        let hidden = m.needs.len() - rows.len();
        if let Some(g) = &m.gaps {
            rows.push(
                kit::text(t::T2, t::W_REGULAR, t::SOFT_BEIGE)
                    .debug_selector(|| "home-gaps".to_string())
                    .whitespace_normal()
                    .px(px(t::S4))
                    .py(px(t::S2))
                    .child(g.clone())
                    .into_any_element(),
            );
        }
        if let Some(n) = self.tap_note(cx) {
            rows.push(
                kit::text(t::T2, t::W_REGULAR, t::SOFT_BEIGE)
                    .debug_selector(|| "home-tap-note".to_string())
                    .whitespace_normal()
                    .px(px(t::S4))
                    .py(px(t::S2))
                    .child(n)
                    .into_any_element(),
            );
        }
        if m.needs.is_empty() && m.gaps.is_none() {
            rows.push(
                kit::text(t::T2, t::W_REGULAR, t::TEXT)
                    .px(px(t::S4))
                    .py(px(t::S2))
                    .child("Nothing waits for you. Super-Agent keeps working.")
                    .into_any_element(),
            );
        }
        if hidden > 0 {
            rows.push(
                kit::button(
                    "home-more",
                    format!("Show {hidden} more"),
                    ButtonKind::Ghost,
                    false,
                    Some(Box::new(cx.listener(|v, _, _, cx| {
                        v.show_all = true;
                        cx.notify();
                    }))),
                )
                .self_start()
                .into_any_element(),
            );
        }
        section("home-needs", "Needs you", m.needs.len(), rows).into_any_element()
    }

    /// What became of the last one-tap sent from here.
    fn tap_note(&self, cx: &Context<Self>) -> Option<String> {
        let o = self.outcomes.read(cx);
        // a held answer says nothing here: the Undo toast does
        let note = o.state.ask.notice.clone();
        note.filter(|n| self.tapped && !n.is_empty())
    }

    /// The Undo toast at the foot of the home. Its button is drawn only while it may be used.
    pub(super) fn undo_toast(&self, m: &Model, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toast = m.toast.clone()?;
        let offered = toast.undo && self.gates.undo && !self.tap_blocked(cx);
        let action = offered.then(|| {
            let key = toast.key.clone();
            kit::button(
                "home-undo",
                "Undo",
                ButtonKind::Ghost,
                false,
                Some(Box::new(cx.listener(move |v, e, _, cx| {
                    if real(e) {
                        v.undo(&key, false, cx);
                    }
                }))),
            )
            .child(kit::keycap("home-undo-key", "U".to_string()))
            .into_any_element()
        });
        Some(
            div()
                .flex_none()
                .flex()
                .justify_center()
                .px(px(t::S5))
                .pt(px(t::S2))
                .pb(px(t::S4))
                .child(kit::toast("home-toast", toast.text, action))
                .into_any_element(),
        )
    }

    fn need_row(&self, i: usize, r: &NeedRow, reading: bool, cx: &mut Context<Self>) -> AnyElement {
        let tool = r.kind == Kind::Tool;
        let mut meta = vec![r.detail.clone(), r.age.clone()];
        meta.extend(r.expires.clone());
        meta.extend(r.snoozed.clone());
        meta.retain(|s| !s.is_empty());
        let mut trailing = vec![];
        if let Some(t) = r.tier {
            trailing.push(kit::composer_chip("home-risk", t.chip()).into_any_element());
        }
        if let Some(tap) = r.one_tap(self.gates).filter(|_| !self.tap_blocked(cx)) {
            let id = super::tap_id(tap);
            // the words are ours for the one answer the server recommends today
            let label = if tap.choice == "retry" {
                "Run again".to_string()
            } else {
                tap.choice.clone()
            };
            trailing.push(
                kit::button(
                    "home-one-tap",
                    label,
                    ButtonKind::Primary,
                    false,
                    Some(Box::new(cx.listener(move |v, e, _, cx| {
                        if real(e) {
                            v.one_tap(&id, false, cx);
                        }
                    }))),
                )
                .child(kit::keycap("home-one-tap-key", "A".to_string()))
                .into_any_element(),
            );
        }
        trailing.push(if r.held && r.kind == Kind::Decision {
            kit::text(t::T2, t::W_REGULAR, t::TEXT)
                .debug_selector(|| "home-held".to_string())
                .child("Answer held")
                .into_any_element()
        } else if reading {
            kit::text(t::T2, t::W_REGULAR, t::TEXT)
                .child("Reading the brief...")
                .into_any_element()
        } else {
            kit::button(
                "home-review",
                if tool { "Open" } else { "Review" },
                ButtonKind::Ghost,
                false,
                Some(Box::new(cx.listener(move |v, _, _, cx| {
                    v.activate(super::Target::Need(i), cx)
                }))),
            )
            .into_any_element()
        });
        row(
            ("home-need", i),
            RowSpec {
                status: Status::Needs,
                title: r.title.clone(),
                meta,
                notes: r.blocks.iter().cloned().collect(),
                trailing,
                current: self.cursor == Some(i),
            },
            Some(Box::new(cx.listener(move |v, _, _, cx| {
                v.activate(super::Target::Need(i), cx)
            }))),
        )
        .into_any_element()
    }

    /// "Lapsed" and "Answered, recorded": nothing to answer there, so each is a count until it is opened.
    pub(super) fn logs(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        [
            (
                "home-lapsed",
                "Lapsed",
                Status::Draft,
                &m.lapsed,
                self.show_lapsed,
            ),
            (
                "home-answered",
                "Answered, recorded",
                Status::Verified,
                &m.answered,
                self.show_answered,
            ),
        ]
        .into_iter()
        .filter(|(_, _, _, log, _)| !log.is_empty())
        .map(|(id, title, status, log, shown)| {
            let toggle = kit::button(
                id,
                if shown { "Hide" } else { "Show" },
                ButtonKind::Ghost,
                false,
                Some(Box::new(cx.listener(move |v, _, _, cx| {
                    let on = if id == "home-lapsed" {
                        &mut v.show_lapsed
                    } else {
                        &mut v.show_answered
                    };
                    *on = !*on;
                    cx.notify();
                }))),
            )
            .self_start()
            .into_any_element();
            let mut rows = vec![toggle];
            if shown {
                rows.extend(log.iter().enumerate().map(|(i, r)| {
                    row(
                        (id, i),
                        RowSpec {
                            status,
                            title: r.title.clone(),
                            meta: r.meta.clone(),
                            notes: vec![],
                            trailing: vec![],
                            current: false,
                        },
                        None,
                    )
                    .into_any_element()
                }));
            }
            section(id, title, log.len(), rows).into_any_element()
        })
        .collect()
    }
}
