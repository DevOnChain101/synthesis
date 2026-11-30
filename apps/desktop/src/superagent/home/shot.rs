//! Development only (feature `shot`): the home alone, on the sample data, inside the panel's frame, offscreen to a PNG.
//! `cargo run -p synthesis-desktop --features shot --example home_shot -- /dir` writes
//! `home-{normal,queue,queue-card,undo,card,empty,loading,error}.png` and `home-welcome{,-empty,-models,-picker}.png` (the main thread is needed, so it is an example, not a test).
//! `main.rs` does not know this view: the shell's own `--view super-agent` shot shows the home once it is wired in.

use std::{path::Path, sync::Arc};

use gpui::{
    AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, px, size,
};

use synthesis_session::UsageEvent;
use synthesis_view::welcome::{Builder, UsageData};

use super::HomeView;
use crate::superagent::chat::shot::welcome_chat;
use crate::superagent::outcomes::OutcomesView;
use crate::superagent::outcomes::model::Screen;
use crate::superagent::outcomes::popup::SAMPLE_NOW;
use crate::superagent::tokens::{self as t, hsla};

/// The panel of the shell (r 12, `--bg`, 1 px stroke) holding the home.
struct Frame(Entity<HomeView>);

impl Render for Frame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let root = div().font(crate::brand::ui_font()).size_full();
        root.p(px(t::S2)).bg(hsla(t::SURFACE)).child(
            div()
                .size_full()
                .rounded(px(t::R_PANEL))
                .bg(hsla(t::BG))
                .border_1()
                .border_color(t::stroke())
                .overflow_hidden()
                .child(self.0.clone()),
        )
    }
}

type Err = Box<dyn std::error::Error + Send + Sync>;

/// Half a year of invented sessions, through the real aggregation (the sample's clock is "today").
fn sample_usage() -> UsageData {
    let today = SAMPLE_NOW / 86_400_000;
    let mut b = Builder::new(0);
    let models = [
        ("anthropic", "claude-sonnet-5-5"),
        ("anthropic", "claude-opus-5"),
        ("openai", "gpt-5.6"),
    ];
    for s in 0..120u64 {
        // denser lately, with gaps
        let ago = (s * s) % 173 / if s % 3 == 0 { 3 } else { 1 };
        let day = today - ago as i64;
        let session = format!("s{s:03}");
        let folder = ["/w/payments-api", "/w/web", "/w/infra"][(s % 3) as usize];
        let (provider, model) = models[(s % 7 % 3) as usize];
        let started = format!(r#"{{"provider":"{provider}","model":"{model}"}}"#);
        for turn in 0..(2 + (s * 7) % 23) {
            let done = format!(
                r#"{{"usage":{{"input_tokens":{},"output_tokens":{},"cache_read_input_tokens":{},"cache_creation_input_tokens":900}}}}"#,
                2_000 + turn * 137,
                600 + turn * 41,
                21_000 + s * 190,
            );
            let sub = (turn % 5 == 4).then_some("a1");
            for (kind, agent, payload) in [
                ("user.message", None, None),
                ("turn.started", sub, Some(started.as_str())),
                ("turn.completed", sub, Some(done.as_str())),
            ] {
                if kind == "user.message" && turn % 3 != 0 {
                    continue;
                }
                b.push(&UsageEvent {
                    session: &session,
                    workspace: folder,
                    ts_s: Some(day * 86_400 + 3_600),
                    kind,
                    agent,
                    payload,
                });
            }
        }
    }
    b.finish()
}

/// `state`: normal, queue, queue-card, card, empty, loading, error, welcome, welcome-empty, welcome-models, welcome-picker.
pub fn render(path: &Path, state: &str, (w, h): (f32, f32)) -> Result<(), Err> {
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
    let win = cx.open_window(size(px(w), px(h)), |window, cx| {
        let o = cx.new(OutcomesView::sample);
        o.update(cx, |o, cx| {
            o.sample_clock();
            if state == "normal" || state == "queue" {
                o.set_waiting_tools(vec![("s1".into(), "Fix the flaky login test".into())], cx);
            }
            if state == "undo" {
                o.state.held = vec![crate::superagent::outcomes::model::Held {
                    outcome: "o_auth".into(),
                    key: "k".into(),
                    decision: Some("d_91bc".into()),
                    until_ms: SAMPLE_NOW + 8_000,
                    undo: false,
                    note: None,
                    done: None,
                    applied: false,
                }];
            }
            if state.starts_with("queue") || state == "undo" {
                o.state.queue = Some(crate::superagent::outcomes::sample::queue());
                o.state.one_tap = true;
            }
            match state {
                "empty" => o.state.items.clear(),
                s if s.starts_with("welcome") => o.state.items.clear(),
                "loading" => o.state.screen = Screen::Loading,
                "error" => o.state.screen = Screen::Unreachable("no endpoint published".into()),
                _ => {}
            }
        });
        let home = cx.new(|cx| {
            let mut v = HomeView::new(o, cx);
            v.shown(window, cx);
            if state == "card" {
                v.review("o_auth", cx);
            }
            if state == "queue-card" {
                v.review_decision("o_auth", Some("d_7f3a".into()), cx);
            }
            if state.starts_with("welcome") {
                v.welcome.set_data(Some(if state == "welcome-empty" {
                    UsageData::default()
                } else {
                    sample_usage()
                }));
                v.welcome.tab = usize::from(state == "welcome-models");
                let chat = welcome_chat(state == "welcome-picker", window, cx);
                v.set_conversation(Some(chat.into()), cx);
            }
            if state == "queue" {
                v.show_lapsed = true;
                v.show_answered = true;
                // the contract row was put off; the cursor is on the one-tap row
                v.snoozed = Some([("d_7f3a".to_string(), SAMPLE_NOW + 3_000_000)].into());
                v.cursor = Some(3);
            }
            v
        });
        cx.new(|_| Frame(home))
    })?;
    cx.run_until_parked();
    let img = cx.capture_screenshot(win.into())?;
    img.save(path)?;
    eprintln!(
        "wrote {} ({}x{})",
        path.display(),
        img.width(),
        img.height()
    );
    Ok(())
}
