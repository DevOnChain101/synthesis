use gpui::{
    Entity, KeyDownEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, px, size,
};
use serde_json::json;
use synthesis_view::outcomes::{DecisionCard, Tier, uncovered};

use super::card::{more_label, shown_rows, why_not};
use super::data::{self, Gates, Target};
use super::*;
use crate::approvals::{Ages, Popup, decision_rows};
use crate::superagent::outcomes::link::{Link, Req};
use crate::superagent::outcomes::model::{Held, Tap};
use crate::superagent::outcomes::popup::SAMPLE_NOW;
use crate::superagent::outcomes::sample;

fn sample_model() -> Model {
    let st = sample::state();
    let mut ages = Ages::default();
    ages.seed("o_auth", SAMPLE_NOW - 9 * 60_000);
    data::build(&st, decision_rows(&st.items, &ages, SAMPLE_NOW), SAMPLE_NOW)
}

#[test]
fn the_sections_are_needs_running_finished_and_nothing_is_dropped() {
    let m = sample_model();
    assert_eq!(m.needs.len(), 1);
    assert_eq!(m.needs[0].age, "9m");
    assert_eq!(m.needs[0].detail, "2 decisions");
    let ids = |v: Vec<&str>| v.into_iter().map(String::from).collect::<Vec<_>>();
    assert_eq!(
        ids(m.running.iter().map(|r| r.id.as_str()).collect()),
        ["o_auth", "o_ci", "o_cfg"]
    );
    assert_eq!(m.finished.len(), 1, "the verified one");
    assert_eq!(m.finished[0].notes, ["Waiting for your acknowledgement"]);
    assert!(m.running[0].notes[0].contains("2 decisions"));
    assert_eq!(m.running[2].status, Status::Blocked);
    assert_eq!(
        m.flat(),
        [
            Target::Need(0),
            Target::Run(0),
            Target::Run(1),
            Target::Run(2),
            Target::Fin(0)
        ]
    );
    assert!(!m.is_empty());
    assert!(Model::default().is_empty());
}

#[test]
fn one_tap_needs_the_gate_an_offer_and_t1() {
    let mut r = sample_model().needs.remove(0);
    let open = Gates {
        one_tap: true,
        ..Gates::SHIPPED
    };
    assert!(r.one_tap(open).is_none(), "the model carries no offer");
    r.tier = Some(Tier::T1);
    r.tap = Some(Tap {
        outcome: "o".into(),
        decision: "d".into(),
        revision: 2,
        brief_sha256: "a".repeat(64),
        choice: "retry".into(),
    });
    assert!(r.one_tap(open).is_some() && r.one_tap(Gates::SHIPPED).is_some());
    assert!(r.one_tap(Gates::default()).is_none(), "the gate is shut");
    for t in [Tier::T0, Tier::T2, Tier::T3] {
        r.tier = Some(t);
        assert!(r.one_tap(open).is_none(), "high risk never");
    }
}

#[test]
fn the_keyboard_map() {
    assert_eq!(act("j", false, false), Some(Act::Down));
    assert_eq!(act("down", false, false), Some(Act::Down));
    assert_eq!(act("k", false, false), Some(Act::Up));
    assert_eq!(act("enter", false, false), Some(Act::Open));
    assert_eq!(act("a", false, false), Some(Act::OneTap));
    assert_eq!(act("u", false, false), Some(Act::Undo));
    assert_eq!(
        act("r", false, false),
        None,
        "R is Retry only with the banner"
    );
    assert_eq!(act("r", true, false), Some(Act::Retry));
    assert_eq!(act("2", false, false), None);
    assert_eq!(act("2", false, true), Some(Act::Kind(1)));
    assert_eq!(act("x", true, true), None);
}

fn brief_card() -> DecisionCard {
    DecisionCard::from_json(&json!({"id": "d1", "kind": "ambiguity", "state": "pending", "revision": 3,
        "brief_sha256": "c".repeat(64), "expires_at": "2030-01-01T00:00:00.000Z",
        "brief": {"why_human": "line one\nline two\nline three\nline four", "alternatives": [{"id": "A", "label": "first"}, {"id": "B", "label": "second"}],
                  "unknowns": ["is it typed?"], "future_field": "shown even so"}}))
    .unwrap()
}

#[test]
fn the_brief_hides_fields_until_opened_and_then_shows_every_one() {
    let c = brief_card();
    let mut p = Popup::new("o".into(), c.clone(), 0);
    assert!(p.send_blocked(), "text is hidden");
    assert!(shown_rows(&p).len() < c.rows.len());
    assert_eq!(more_label(&p).as_deref(), Some("Show 3 more sections"));
    assert_eq!(why_not(&p, 10_000).as_deref(), Some("Choose an answer"));
    p.ask.choose(0);
    assert_eq!(
        why_not(&p, 10_000).as_deref(),
        Some("Open the whole brief first")
    );
    p.toggle_full();
    assert_eq!(why_not(&p, 10_000), None);
    let all: String = shown_rows(&p)
        .iter()
        .map(|r| format!("{}\n{}\n", r.label, r.text))
        .collect();
    let brief = json!({"why_human": "line one\nline two\nline three\nline four",
        "alternatives": [{"id": "A", "label": "first"}, {"id": "B", "label": "second"}],
        "unknowns": ["is it typed?"], "future_field": "shown even so"});
    assert_eq!(uncovered(&brief, &all), Vec::<String>::new(), "{all}");
    assert_eq!(more_label(&p).as_deref(), Some("Show less"));
}

fn open(
    cx: &mut TestAppContext,
) -> (
    Entity<HomeView>,
    Entity<OutcomesView>,
    &mut VisualTestContext,
) {
    cx.update(gpui_component::init);
    let (h, v) = cx.add_window_view(|window, cx| {
        let o = cx.new(OutcomesView::sample);
        o.update(cx, |o, _| o.sample_clock());
        let mut h = HomeView::new(o, cx);
        h.shown(window, cx);
        h
    });
    v.simulate_resize(size(px(900.), px(900.)));
    v.run_until_parked();
    let o = h.read_with(v, |h, _| h.outcomes.clone());
    (h, o, v)
}

fn press(v: &mut VisualTestContext, h: &Entity<HomeView>, key: &str, m: Modifiers) -> bool {
    let ev = KeyDownEvent {
        keystroke: Keystroke {
            modifiers: m,
            key: key.into(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    };
    let r = h.update(v, |h, cx| h.on_key(&ev, cx));
    v.run_until_parked();
    r
}

fn alt() -> Modifiers {
    Modifiers {
        alt: true,
        ..Default::default()
    }
}

fn clock(v: &mut VisualTestContext, o: &Entity<OutcomesView>, ms: i64) {
    o.update(v, |o, _| o.pop.fixed_now = Some(ms));
}

fn chosen(v: &mut VisualTestContext, h: &Entity<HomeView>) -> Option<Option<usize>> {
    h.read_with(v, |h, _| {
        h.open
            .as_ref()?
            .popup
            .as_ref()
            .and_then(|p| p.ask.picker.as_ref().map(|k| k.cursor()))
    })
}

#[gpui::test]
fn review_opens_the_card_in_place_of_the_row_with_nothing_preselected(cx: &mut TestAppContext) {
    let (h, _o, v) = open(cx);
    assert!(v.debug_bounds("sa-home").is_some());
    assert!(v.debug_bounds("home-needs-sec").is_some());
    assert!(v.debug_bounds("home-need-0").is_some(), "the row");
    assert!(v.debug_bounds("home-card").is_none());
    h.update(v, |h, cx| h.review("o_auth", cx));
    v.run_until_parked();
    assert!(v.debug_bounds("home-card").is_some(), "the card");
    assert!(
        v.debug_bounds("home-need-0").is_none(),
        "in place of the row"
    );
    assert_eq!(chosen(v, &h), Some(None), "nothing preselected");
    assert!(v.debug_bounds("home-opt-0").is_some());
    // Esc closes it, the row is back
    assert!(press(v, &h, "escape", Modifiers::default()));
    assert!(v.debug_bounds("home-card").is_none());
    assert!(v.debug_bounds("home-need-0").is_some());
}

#[gpui::test]
fn the_card_keys_wait_400ms_and_send_needs_a_choice_and_an_opened_brief(cx: &mut TestAppContext) {
    let (h, o, v) = open(cx);
    h.update(v, |h, cx| h.review("o_auth", cx));
    v.run_until_parked();
    let none = Modifiers::default();
    // inside the guard: a digit chooses nothing
    clock(v, &o, SAMPLE_NOW + 100);
    press(v, &h, "1", none);
    assert_eq!(chosen(v, &h), Some(None));
    clock(v, &o, SAMPLE_NOW + 500);
    press(v, &h, "1", none);
    assert_eq!(chosen(v, &h), Some(Some(0)), "a choice, not a send");
    let answers = o.read_with(v, |o, _| o.state.answers);
    press(v, &h, "enter", none);
    let hidden = h.read_with(v, |h, _| {
        h.open
            .as_ref()
            .unwrap()
            .popup
            .as_ref()
            .unwrap()
            .send_blocked()
    });
    let after = o.read_with(v, |o, _| o.state.answers);
    if hidden {
        assert_eq!(after, answers, "Send is refused while text is hidden");
        press(v, &h, "tab", none);
        press(v, &h, "enter", none);
    }
    // the sample answers locally and sends nothing: its reply is counted
    assert_eq!(o.read_with(v, |o, _| o.state.answers), answers + 1);
}

#[gpui::test]
fn alt_a_walks_the_waiting_rows_and_j_k_move_the_cursor(cx: &mut TestAppContext) {
    let (h, _o, v) = open(cx);
    assert!(press(v, &h, "j", Modifiers::default()));
    assert_eq!(h.read_with(v, |h, _| h.cursor), Some(0));
    assert!(press(v, &h, "j", Modifiers::default()));
    assert_eq!(h.read_with(v, |h, _| h.cursor), Some(1));
    assert!(press(v, &h, "k", Modifiers::default()));
    assert_eq!(h.read_with(v, |h, _| h.cursor), Some(0));
    assert!(press(v, &h, "a", alt()));
    assert!(
        v.debug_bounds("home-card").is_some(),
        "Alt+A opens the oldest decision inline"
    );
}

#[gpui::test]
fn loading_error_and_empty_states(cx: &mut TestAppContext) {
    let (h, o, v) = open(cx);
    o.update(v, |o, cx| {
        o.state.set_screen(Screen::Loading);
        cx.notify();
    });
    v.run_until_parked();
    assert!(v.debug_bounds("home-skeleton").is_some());
    o.update(v, |o, cx| {
        o.state
            .set_screen(Screen::Unreachable("no endpoint".into()));
        cx.notify();
    });
    v.run_until_parked();
    assert!(v.debug_bounds("home-banner").is_some());
    assert!(v.debug_bounds("home-retry").is_some());
    assert!(press(v, &h, "r", Modifiers::default()), "R retries");
    assert!(
        !o.read_with(v, |o, _| o.state.ask.sending),
        "a retry is not an answer"
    );
    o.update(v, |o, cx| {
        o.state.set_screen(Screen::Ready);
        o.state.items.clear();
        cx.notify();
    });
    v.run_until_parked();
    assert!(v.debug_bounds("home-empty").is_some());
    assert!(v.debug_bounds("home-kind-0").is_some());
    assert_eq!(
        o.read_with(v, |o, _| o.state.picker.clone()),
        None,
        "nothing is open yet"
    );
    assert!(press(v, &h, "2", Modifiers::default()));
    assert_eq!(
        o.read_with(v, |o, _| o.state.picker.as_ref().map(|p| p.cursor)),
        Some(Some(1)),
        "the picker rows open with the kind the person chose"
    );
}

#[gpui::test]
fn the_conversation_slot_is_at_the_bottom(cx: &mut TestAppContext) {
    let (_h, _o, v) = open(cx);
    let slot = v.debug_bounds("home-conversation").unwrap();
    let fin = v.debug_bounds("home-finished-sec").unwrap();
    assert!(slot.origin.y >= fin.origin.y + fin.size.height - px(1.));
}

#[gpui::test]
fn the_conversation_slot_is_there_when_the_home_is_empty(cx: &mut TestAppContext) {
    let (_h, o, v) = open(cx);
    o.update(v, |o, cx| {
        o.state.set_screen(Screen::Ready);
        o.state.items.clear();
        cx.notify();
    });
    v.run_until_parked();
    assert!(v.debug_bounds("home-empty").is_some());
    assert!(
        v.debug_bounds("home-conversation").is_some(),
        "the chat must not vanish on a fresh home"
    );
}

fn usage() -> synthesis_view::welcome::UsageData {
    let mut b = synthesis_view::welcome::Builder::new(0);
    let ts = SAMPLE_NOW / 1000;
    for (session, folder, ago) in [("a", "/w/one", 0), ("b", "/w/two", 40)] {
        for (kind, payload) in [
            ("user.message", None),
            ("turn.started", Some(r#"{"model":"m","provider":"p"}"#)),
            (
                "turn.completed",
                Some(r#"{"usage":{"input_tokens":10,"output_tokens":5}}"#),
            ),
        ] {
            b.push(&synthesis_session::UsageEvent {
                session,
                workspace: folder,
                ts_s: Some(ts - ago * 86_400),
                kind,
                agent: None,
                payload,
            });
        }
    }
    b.finish()
}

fn welcome_with(
    cx: &mut TestAppContext,
    data: Option<synthesis_view::welcome::UsageData>,
) -> (Entity<HomeView>, &mut VisualTestContext) {
    let (h, o, v) = open(cx);
    o.update(v, |o, cx| {
        o.state.set_screen(Screen::Ready);
        o.state.items.clear();
        cx.notify();
    });
    h.update(v, |h, cx| {
        h.welcome.set_data(data);
        cx.notify();
    });
    v.run_until_parked();
    (h, v)
}

#[gpui::test]
fn the_welcome_page_shows_only_the_figures_the_store_has(cx: &mut TestAppContext) {
    let (h, v) = welcome_with(cx, Some(usage()));
    for id in [
        "home-greeting",
        "sa-usage-sessions",
        "sa-usage-messages",
        "sa-usage-tokens",
        "sa-usage-days",
        "sa-usage-favourite",
        "sa-usage-heatmap",
        "sa-usage-foot",
        "home-kind-0",
    ] {
        assert!(v.debug_bounds(id).is_some(), "{id}");
    }
    assert!(
        v.debug_bounds("sa-usage-cache").is_none(),
        "cache use was never reported"
    );
    // the controls by keyboard
    h.update(v, |h, cx| {
        assert!(h.card_control_key(0, "right", cx));
        assert!(h.card_control_key(2, "right", cx));
        assert!(h.card_control_key(1, "down", cx));
        assert!(h.card_control_key(1, "enter", cx));
        assert!(!h.card_control_key(0, "x", cx));
    });
    v.run_until_parked();
    h.read_with(v, |h, _| {
        assert_eq!(
            (h.welcome.tab, h.welcome.range, h.welcome.menu),
            (1, 1, true)
        );
        assert_eq!(h.welcome.workspace.as_deref(), Some("/w/one"));
    });
    assert!(v.debug_bounds("sa-usage-model-0").is_some());
    assert!(v.debug_bounds("sa-usage-ws-2").is_some());
    h.update(v, |h, cx| h.card_control_key(1, "escape", cx));
    v.run_until_parked();
    assert!(v.debug_bounds("sa-usage-ws-0").is_none());
    // and by pointer
    let at = v.debug_bounds("sa-usage-tabs-seg-0").unwrap().center();
    v.simulate_click(at, Modifiers::default());
    v.run_until_parked();
    assert!(v.debug_bounds("sa-usage-heatmap").is_some());
    let at = v.debug_bounds("sa-usage-workspace").unwrap().center();
    v.simulate_click(at, Modifiers::default());
    v.run_until_parked();
    assert!(v.debug_bounds("sa-usage-ws-0").is_some());
    v.simulate_click(at, Modifiers::default());
    v.run_until_parked();
    assert!(
        v.debug_bounds("sa-usage-ws-0").is_none(),
        "the button closes it"
    );
}

#[gpui::test]
fn an_empty_store_says_so_and_an_unreadable_one_hides_the_card(cx: &mut TestAppContext) {
    let (h, v) = welcome_with(cx, Some(Default::default()));
    assert!(v.debug_bounds("sa-usage-empty").is_some());
    assert!(v.debug_bounds("sa-usage-sessions").is_none());
    h.update(v, |h, cx| {
        h.welcome.set_data(None);
        cx.notify();
    });
    v.run_until_parked();
    assert!(v.debug_bounds("sa-usage").is_none());
    assert!(v.debug_bounds("home-greeting").is_some());
}

#[gpui::test]
fn the_usage_is_read_off_the_page_from_the_store_of_the_home(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("synt.db"), "this is no database").unwrap();
    let (h, o, v) = open(cx);
    let path = dir.path().to_path_buf();
    // not the welcome page: nothing is read
    h.update(v, |h, cx| {
        h.welcome.home = Some(path);
        cx.notify();
    });
    v.run_until_parked();
    assert!(v.debug_bounds("sa-usage").is_none());
    assert!(
        v.debug_bounds("home-needs-sec").is_some(),
        "the queue stays"
    );
    o.update(v, |o, cx| {
        o.state.items.clear();
        cx.notify();
    });
    v.run_until_parked();
    assert!(
        v.debug_bounds("sa-usage").is_none(),
        "a damaged store hides the card"
    );
    assert!(v.debug_bounds("home-greeting").is_some());
}

#[gpui::test]
fn a_started_conversation_replaces_the_welcome_page(cx: &mut TestAppContext) {
    let (h, v) = welcome_with(cx, Some(usage()));
    h.update(v, |h, cx| h.set_chat_rows(2, cx));
    v.run_until_parked();
    assert!(v.debug_bounds("home-empty").is_none());
    assert!(v.debug_bounds("home-needs-sec").is_none());
    assert!(v.debug_bounds("home-conversation").is_some());
    assert!(!press(v, &h, "2", Modifiers::default()), "no kinds here");
}

#[test]
fn workspaces_with_one_name_are_told_apart() {
    let roots = ["/a/api", "/b/api", "/c/web"].map(String::from);
    assert_eq!(
        super::welcome::workspace_labels(&roots),
        ["a/api", "b/api", "web"]
    );
}

#[gpui::test]
fn the_queue_makes_one_row_per_decision_with_tier_blocks_and_real_age(cx: &mut TestAppContext) {
    let (h, o, v) = open(cx);
    o.update(v, |o, cx| {
        o.state.queue = Some(sample::queue());
        cx.notify();
    });
    v.run_until_parked();
    let m = h.read_with(v, |h, cx| h.model(cx));
    let ids: Vec<_> = m.needs.iter().map(|r| r.id()).collect();
    assert_eq!(ids, ["o_cfg", "d_7f3a", "d_91bc"], "the server's order");
    assert_eq!(
        o.read_with(v, |o, _| o.waiting_count()),
        3,
        "lapsed asks nothing"
    );
    let r = &m.needs[1];
    assert_eq!(r.detail, "Decision \u{b7} approval needed");
    assert_eq!(r.age, "9m");
    assert_eq!(r.expires.as_deref(), Some("expires in 22h"));
    assert_eq!(
        r.blocks.as_deref(),
        Some("blocks w3 \u{b7} 2 waiting on it")
    );
    assert_eq!(r.tier, Some(Tier::T2));
    assert_eq!(m.needs[0].detail, "Contract v2 waits for approval");
    assert!(
        m.needs[2].one_tap(Gates::SHIPPED).is_none(),
        "the engine does not take it"
    );
    assert_eq!((m.lapsed.len(), m.answered.len()), (1, 1));
    assert_eq!(m.running[0].notes, ["w3, w5 wait for your decision"]);
    assert!(v.debug_bounds("home-risk").is_some());
    assert!(v.debug_bounds("home-need-2").is_some());
    // collapsed until asked for
    assert!(v.debug_bounds("home-lapsed-sec").is_some());
    assert!(v.debug_bounds("home-lapsed-0").is_none());
    // Review opens the card of the row's own decision, in its place only
    h.update(v, |h, cx| h.activate(Target::Need(2), cx));
    v.run_until_parked();
    assert!(v.debug_bounds("home-card").is_some());
    assert!(
        v.debug_bounds("home-need-1").is_some(),
        "the other decision stays a row"
    );
    assert!(v.debug_bounds("home-need-2").is_none());
    assert_eq!(
        h.read_with(v, |h, _| h
            .open
            .as_ref()
            .unwrap()
            .popup
            .as_ref()
            .unwrap()
            .card
            .id
            .clone()),
        "d_91bc"
    );
}

#[gpui::test]
fn a_row_to_confirm_is_never_folded_behind_show_more(cx: &mut TestAppContext) {
    let (_h, o, v) = open(cx);
    o.update(v, |o, cx| {
        let mut q = sample::queue();
        let t3 = q.queue.rows[0].clone();
        q.queue.rows = std::iter::repeat_n(t3, 7).collect();
        o.state.queue = Some(q);
        cx.notify();
    });
    v.run_until_parked();
    assert!(v.debug_bounds("home-need-6").is_some());
    assert!(v.debug_bounds("home-more").is_none());
}

#[test]
fn the_queues_gaps_and_records_keep_the_welcome_page_away() {
    assert!(Model::default().is_empty());
    let gap = Model {
        gaps: Some("1 outcome could not be read".into()),
        ..Model::default()
    };
    assert!(!gap.is_empty());
    let st = {
        let mut st = sample::state();
        st.queue = Some(sample::queue());
        st
    };
    let m = data::build(&st, vec![], SAMPLE_NOW);
    let only_records = Model {
        lapsed: m.lapsed,
        ..Model::default()
    };
    assert!(!only_records.is_empty());
}

#[test]
fn a_model_name_is_cut_for_the_card() {
    let long = format!("p/{}", "x".repeat(5000));
    let l = super::welcome::model_label(&long);
    assert_eq!(l.chars().count(), 81);
    assert!(l.ends_with('\u{2026}'));
    assert_eq!(super::welcome::model_label("p/m"), "p/m");
}

#[gpui::test]
fn the_workspace_menu_goes_when_something_waits_for_the_person(cx: &mut TestAppContext) {
    let (h, v) = welcome_with(cx, Some(usage()));
    h.update(v, |h, cx| h.card_control_key(1, "enter", cx));
    v.run_until_parked();
    assert!(v.debug_bounds("sa-usage-ws-0").is_some());
    let o = h.read_with(v, |h, _| h.outcomes.clone());
    o.update(v, |o, cx| {
        o.set_chat_asks(
            vec![("ask:1".into(), "Super-Agent: Bash needs permission".into())],
            cx,
        )
    });
    v.run_until_parked();
    assert!(v.debug_bounds("sa-usage-ws-0").is_none());
    assert!(!h.read_with(v, |h, _| h.welcome.menu));
}

// ------------------------------------------------------------------------------------ one-tap and snooze

/// The home on the sample queue: the contract (T3), `d_7f3a` (T2), then `d_91bc` (T1, offered).
fn tap_home(
    cx: &mut TestAppContext,
) -> (
    Entity<HomeView>,
    Entity<OutcomesView>,
    &mut VisualTestContext,
) {
    let (h, o, v) = open(cx);
    o.update(v, |o, cx| {
        o.state.queue = Some(sample::queue());
        o.state.one_tap = true;
        cx.notify();
    });
    clock(v, &o, SAMPLE_NOW);
    redraw(v, &h);
    (h, o, v)
}

fn redraw(v: &mut VisualTestContext, h: &Entity<HomeView>) {
    h.update(v, |_, cx| cx.notify());
    v.run_until_parked();
}

/// The clock moves and the home draws.
fn wait(v: &mut VisualTestContext, h: &Entity<HomeView>, o: &Entity<OutcomesView>, ms: i64) {
    clock(v, o, SAMPLE_NOW + ms);
    redraw(v, h);
}

/// Answers sent (the sample replies at once: nothing leaves the window).
fn sent(v: &mut VisualTestContext, o: &Entity<OutcomesView>) -> u64 {
    o.read_with(v, |o, _| o.state.answers)
}

fn click(v: &mut VisualTestContext, id: &'static str) {
    let b = v.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
    v.simulate_click(b.center(), Modifiers::default());
    v.run_until_parked();
}

#[gpui::test]
fn the_a_key_sends_only_from_a_cursor_that_has_stood_on_the_offered_row(cx: &mut TestAppContext) {
    let (h, o, v) = tap_home(cx);
    let none = Modifiers::default;
    assert!(v.debug_bounds("home-one-tap").is_some(), "the button");
    // no cursor, then the cursor on the T3 and the T2 row: nothing, however long
    assert!(!press(v, &h, "a", none()));
    for n in 1..=2 {
        press(v, &h, "j", none());
        redraw(v, &h);
        wait(v, &h, &o, n * 10_000);
        assert!(!press(v, &h, "a", none()), "row {n}");
    }
    press(v, &h, "j", none());
    redraw(v, &h);
    assert!(!press(v, &h, "a", none()), "just arrived");
    wait(v, &h, &o, 20_000 + ARM_MS - 1);
    assert!(!press(v, &h, "a", none()), "not yet");
    wait(v, &h, &o, 20_000 + ARM_MS);
    // a held key answers nothing
    let held = KeyDownEvent {
        keystroke: Keystroke::parse("a").unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    h.update(v, |h, cx| h.on_key(&held, cx));
    assert_eq!(sent(v, &o), 0);
    assert!(press(v, &h, "a", none()));
    assert_eq!(sent(v, &o), 1);
    assert!(v.debug_bounds("home-tap-note").is_some(), "what came of it");
    // the same row again: it waits again
    assert!(!press(v, &h, "a", none()));
    assert_eq!(sent(v, &o), 1);
}

#[gpui::test]
fn a_row_that_moves_or_changes_under_the_cursor_waits_again(cx: &mut TestAppContext) {
    let (h, o, v) = tap_home(cx);
    for _ in 0..3 {
        press(v, &h, "j", Modifiers::default());
    }
    redraw(v, &h);
    wait(v, &h, &o, 10_000);
    // the brief moved: it is another row, even before the next draw
    o.update(v, |o, _| {
        o.state.queue.as_mut().unwrap().queue.rows[2].revision += 1;
    });
    assert!(!press(v, &h, "a", Modifiers::default()));
    redraw(v, &h);
    assert!(!press(v, &h, "a", Modifiers::default()));
    wait(v, &h, &o, 10_000 + ARM_MS);
    assert!(press(v, &h, "a", Modifiers::default()));
    assert_eq!(sent(v, &o), 1);
}

#[gpui::test]
fn a_click_needs_a_row_that_stayed_put(cx: &mut TestAppContext) {
    let (h, o, v) = tap_home(cx);
    click(v, "home-one-tap");
    assert_eq!(sent(v, &o), 0, "just drawn");
    wait(v, &h, &o, ARM_MS);
    // a row above is answered: the button is somewhere else now
    o.update(v, |o, cx| {
        o.state.queue.as_mut().unwrap().queue.rows.remove(0);
        cx.notify();
    });
    v.run_until_parked();
    click(v, "home-one-tap");
    assert_eq!(sent(v, &o), 0, "moved under the pointer");
    wait(v, &h, &o, 2 * ARM_MS);
    click(v, "home-one-tap");
    assert_eq!(sent(v, &o), 1);
    assert!(
        v.debug_bounds("home-card").is_none(),
        "the click opened no card"
    );
}

#[gpui::test]
fn nothing_is_one_tapped_while_something_else_is_pending_or_without_the_offer(
    cx: &mut TestAppContext,
) {
    let (h, o, v) = tap_home(cx);
    for _ in 0..3 {
        press(v, &h, "j", Modifiers::default());
    }
    redraw(v, &h);
    let mut t = 0;
    let mut blocked = |v: &mut VisualTestContext, what: &str| {
        t += 10_000;
        wait(v, &h, &o, t);
        assert!(v.debug_bounds("home-one-tap").is_none(), "{what}");
        press(v, &h, "a", Modifiers::default());
        assert_eq!(sent(v, &o), 0, "{what}");
    };
    // a chat's permission question
    o.update(v, |o, cx| {
        o.set_chat_asks(vec![("chat:1".into(), "Run a command".into())], cx)
    });
    blocked(v, "chat ask");
    o.update(v, |o, cx| o.set_chat_asks(vec![], cx));
    // the kind picker, the enable dialog, an answer in flight, an older engine
    o.update(v, |o, cx| {
        o.state.open_picker();
        cx.notify();
    });
    blocked(v, "picker");
    o.update(v, |o, cx| {
        o.state.picker = None;
        o.state.ask.sending = true;
        cx.notify();
    });
    blocked(v, "in flight");
    o.update(v, |o, cx| {
        o.state.ask.sending = false;
        o.state.one_tap = false;
        cx.notify();
    });
    blocked(v, "no feature");
    o.update(v, |o, cx| {
        o.state.one_tap = true;
        cx.notify();
    });
    // an open card
    h.update(v, |h, cx| {
        h.review_decision("o_auth", Some("d_7f3a".into()), cx)
    });
    blocked(v, "card");
    // it all closed: the delay starts over
    assert!(press(v, &h, "escape", Modifiers::default()));
    redraw(v, &h);
    assert!(v.debug_bounds("home-one-tap").is_some());
    assert!(!press(v, &h, "a", Modifiers::default()));
    assert_eq!(sent(v, &o), 0);
}

#[test]
fn a_snoozed_row_says_until_when_and_goes_to_the_end_of_its_tier_only() {
    let mut st = sample::state();
    st.queue = Some(sample::queue());
    let rows = crate::approvals::queue_rows(vec![], &sample::queue().queue, SAMPLE_NOW);
    let mut m = data::build(&st, rows, SAMPLE_NOW);
    // two rows of one tier
    m.needs[2].tier = Some(Tier::T2);
    let n = m.needs.len();
    let until = [("d_7f3a".to_string(), SAMPLE_NOW + 3_600_000)].into();
    data::snooze(&mut m, &until, SAMPLE_NOW, 60);
    let ids: Vec<_> = m.needs.iter().map(|r| r.id().to_string()).collect();
    assert_eq!(ids, ["o_cfg", "d_91bc", "d_7f3a"]);
    assert_eq!(m.needs.len(), n, "nothing leaves the count");
    // 22:13:20Z plus an hour, one hour east
    assert_eq!(m.needs[2].snoozed.as_deref(), Some("snoozed until 00:13"));
    // over: it says nothing
    data::snooze(&mut m, &until, SAMPLE_NOW + 3_600_000, 60);
    assert!(m.needs.iter().all(|r| r.snoozed.is_none()));
}

#[gpui::test]
fn snooze_on_the_card_is_kept_on_disk_never_past_expiry_and_pruned(cx: &mut TestAppContext) {
    let (h, o, v) = tap_home(cx);
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let stale = [("gone".to_string(), SAMPLE_NOW + 9_000_000)].into();
    h.update(v, |h, _| {
        h.welcome.home = Some(home.clone());
        h.snoozed = Some(stale);
    });
    // this one expires in ten minutes
    o.update(v, |o, _| {
        o.state.queue.as_mut().unwrap().queue.rows[1].expires_ms = Some(SAMPLE_NOW + 600_000);
    });
    h.update(v, |h, cx| {
        h.review_decision("o_auth", Some("d_7f3a".into()), cx)
    });
    v.run_until_parked();
    click(v, "home-snooze");
    assert!(v.debug_bounds("home-card").is_none(), "the card closed");
    assert_eq!(h.read_with(v, |h, cx| h.model(cx).needs.len()), 3);
    let saved = crate::last_session::load_snoozed(&home);
    assert_eq!(
        saved,
        [("d_7f3a".to_string(), SAMPLE_NOW + 600_000)].into(),
        "capped at expiry; the gone one is pruned"
    );
    assert_eq!(sent(v, &o), 0);
}

/// The sample queue with `n` offered rows, all shown, in a window too low for them.
fn long_tap_home(
    cx: &mut TestAppContext,
    n: usize,
) -> (
    Entity<HomeView>,
    Entity<OutcomesView>,
    &mut VisualTestContext,
) {
    let (h, o, v) = tap_home(cx);
    o.update(v, |o, cx| {
        let rows = &mut o.state.queue.as_mut().unwrap().queue.rows;
        let offered = rows[2].clone();
        rows.retain(|r| r.source == synthesis_view::outcomes::Source::Lapsed);
        for i in 0..n {
            let mut r = offered.clone();
            r.decision_id = Some(format!("d{i:02}"));
            rows.push(r);
        }
        cx.notify();
    });
    h.update(v, |h, _| h.show_all = true);
    v.simulate_resize(size(px(900.), px(360.)));
    redraw(v, &h);
    (h, o, v)
}

#[gpui::test]
fn the_cursor_row_scrolls_into_view_and_a_answers_only_a_row_that_is_seen(cx: &mut TestAppContext) {
    let (h, o, v) = long_tap_home(cx, 12);
    for i in 0..11 {
        press(v, &h, "j", Modifiers::default());
        redraw(v, &h);
        assert!(h.read_with(v, |h, _| h.in_view(i)), "row {i}");
    }
    let down = h.read_with(v, |h, _| h.scroll.offset());
    assert!(down.y < px(0.), "it scrolled");
    // scrolled away by hand: the cursor stays, the row is not seen
    let top = gpui::point(px(0.), px(0.));
    h.update(v, |h, _| h.scroll.set_offset(top));
    redraw(v, &h);
    wait(v, &h, &o, ARM_MS);
    assert!(!h.read_with(v, |h, _| h.in_view(10)));
    assert!(!press(v, &h, "a", Modifiers::default()), "off screen");
    assert_eq!(sent(v, &o), 0);
    h.update(v, |h, _| h.scroll.set_offset(down));
    redraw(v, &h);
    assert!(press(v, &h, "a", Modifiers::default()));
    assert_eq!(sent(v, &o), 1);
    // back up with K: followed too
    for _ in 0..10 {
        press(v, &h, "k", Modifiers::default());
        redraw(v, &h);
    }
    assert!(h.read_with(v, |h, _| h.in_view(0)));
}

#[gpui::test]
fn alt_a_scrolls_to_what_it_opens(cx: &mut TestAppContext) {
    let (h, _o, v) = long_tap_home(cx, 12);
    h.update(v, |h, _| {
        h.scroll.set_offset(gpui::point(px(0.), px(-400.)))
    });
    redraw(v, &h);
    assert!(!h.read_with(v, |h, _| h.in_view(0)));
    press(v, &h, "a", alt());
    redraw(v, &h);
    let (row, view) = h.read_with(v, |h, _| (h.placed.borrow()[&0], h.scroll.bounds()));
    assert!(
        row.top() >= view.top() && row.top() < view.bottom(),
        "{row:?} in {view:?}"
    );
}

#[gpui::test]
fn a_change_of_window_activation_starts_the_delay_again(cx: &mut TestAppContext) {
    let (h, o, v) = tap_home(cx);
    for _ in 0..3 {
        press(v, &h, "j", Modifiers::default());
    }
    redraw(v, &h);
    v.update(|window, _| window.activate_window());
    v.run_until_parked();
    wait(v, &h, &o, 10_000);
    v.deactivate_window();
    v.run_until_parked();
    wait(v, &h, &o, 20_000);
    v.update(|window, _| window.activate_window());
    v.run_until_parked();
    assert!(!press(v, &h, "a", Modifiers::default()), "just came back");
    click(v, "home-one-tap");
    assert_eq!(sent(v, &o), 0, "the click waits too");
    wait(v, &h, &o, 20_000 + ARM_MS);
    assert!(press(v, &h, "a", Modifiers::default()));
    assert_eq!(sent(v, &o), 1);
}

fn held(key: &str, decision: &str) -> Held {
    Held {
        outcome: "o_auth".into(),
        key: key.into(),
        decision: Some(decision.into()),
        until_ms: SAMPLE_NOW + 10_000,
        undo: false,
        note: None,
        done: None,
        applied: false,
    }
}

fn hold(v: &mut VisualTestContext, h: &Entity<HomeView>, o: &Entity<OutcomesView>, all: Vec<Held>) {
    o.update(v, |o, cx| {
        o.state.held = all;
        cx.notify();
    });
    redraw(v, h);
}

fn undone(rx: &std::sync::mpsc::Receiver<Req>) -> Vec<String> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|r| match r {
            Req::Undo(k) => Some(k),
            _ => None,
        })
        .collect()
}

#[test]
fn the_toast_says_what_is_held_and_offers_undo_only_while_it_can_be_sent() {
    let mut st = sample::state();
    let say = |st: &crate::superagent::outcomes::model::State, now| {
        data::build(st, vec![], now).toast.unwrap()
    };
    st.held = vec![held("k1", "d_91bc")];
    let t = say(&st, SAMPLE_NOW);
    assert!(
        t.undo && t.text.starts_with("Answer: sent, applies in 10 s"),
        "{t:?}"
    );
    let t = say(&st, SAMPLE_NOW + 11_000);
    assert!(
        t.undo && t.text.contains("waiting for Super-Agent"),
        "{t:?}"
    );
    st.held.push(held("k2", "d_7f3a"));
    st.held[1].decision = None;
    let t = say(&st, SAMPLE_NOW);
    assert_eq!(t.key, "k2", "the newest");
    assert!(t.text.starts_with("Contract approval") && t.text.ends_with("1 more held"));
    st.held[1].undo = true;
    assert!(!say(&st, SAMPLE_NOW).undo, "once");
    for h in &mut st.held {
        h.done = Some(("Undone: nothing was applied".into(), SAMPLE_NOW));
    }
    let t = say(&st, SAMPLE_NOW);
    assert!(!t.undo && t.text.contains("Undone"), "{t:?}");
    st.held = vec![held("k1", "d_91bc")];
    st.screen = Screen::Unreachable("gone".into());
    let t = say(&st, SAMPLE_NOW);
    assert!(
        !t.undo && t.text.contains("waiting for Super-Agent"),
        "{t:?}"
    );
    st.screen = Screen::Ready;
    st.items[0].row.goal = "x".repeat(500);
    assert!(say(&st, SAMPLE_NOW).text.chars().count() < 100, "cut");
    st.held.clear();
    assert!(data::build(&st, vec![], SAMPLE_NOW).toast.is_none());
}

#[gpui::test]
fn u_and_the_button_follow_the_one_tap_rules(cx: &mut TestAppContext) {
    let (h, o, v) = tap_home(cx);
    let (link, rx) = Link::fake();
    o.update(v, |o, _| o.set_link(link));
    let none = Modifiers::default;
    assert!(v.debug_bounds("home-toast").is_none());
    assert!(!press(v, &h, "u", none()), "nothing is held");
    hold(v, &h, &o, vec![held("k1", "d_91bc")]);
    assert!(v.debug_bounds("home-toast").is_some());
    assert!(v.debug_bounds("home-held").is_some(), "the row says so");
    assert!(v.debug_bounds("home-one-tap").is_none(), "no second answer");
    // the delay
    assert!(!press(v, &h, "u", none()));
    click(v, "home-undo");
    assert_eq!(undone(&rx), Vec::<String>::new());
    // a card over it: no button, no key, and the delay starts over
    h.update(v, |h, cx| {
        h.review_decision("o_auth", Some("d_7f3a".into()), cx)
    });
    wait(v, &h, &o, 2_000);
    assert!(v.debug_bounds("home-toast").is_some());
    assert!(v.debug_bounds("home-undo").is_none());
    press(v, &h, "u", none());
    assert!(press(v, &h, "escape", none()));
    redraw(v, &h);
    assert!(!press(v, &h, "u", none()), "just back");
    assert_eq!(undone(&rx), Vec::<String>::new());
    // a newer answer is a new toast
    wait(v, &h, &o, 3_000);
    hold(v, &h, &o, vec![held("k1", "d_91bc"), held("k2", "d_7f3a")]);
    assert!(!press(v, &h, "u", none()), "the new one waits");
    // the window went and came
    v.update(|window, _| window.activate_window());
    v.run_until_parked();
    wait(v, &h, &o, 4_000);
    v.deactivate_window();
    v.run_until_parked();
    v.update(|window, _| window.activate_window());
    v.run_until_parked();
    assert!(!press(v, &h, "u", none()));
    wait(v, &h, &o, 4_000 + ARM_MS);
    // a held key does nothing
    let ev = KeyDownEvent {
        keystroke: Keystroke {
            modifiers: none(),
            key: "u".into(),
            key_char: None,
        },
        is_held: true,
        prefer_character_input: false,
    };
    assert!(!h.update(v, |h, cx| h.on_key(&ev, cx)));
    assert!(press(v, &h, "u", none()));
    assert_eq!(undone(&rx), ["k2"]);
    wait(v, &h, &o, 10_000);
    click(v, "home-undo");
    assert_eq!(undone(&rx), ["k2"], "the click after the same delay");
}

#[gpui::test]
fn a_card_whose_answer_is_held_closes(cx: &mut TestAppContext) {
    let (h, o, v) = tap_home(cx);
    h.update(v, |h, cx| {
        h.review_decision("o_auth", Some("d_7f3a".into()), cx)
    });
    redraw(v, &h);
    assert!(v.debug_bounds("home-card").is_some());
    hold(v, &h, &o, vec![held("k1", "d_7f3a")]);
    assert!(v.debug_bounds("home-card").is_none());
    // a card opened by outcome alone closes too: it does not move on over the toast
    hold(v, &h, &o, vec![]);
    h.update(v, |h, cx| h.review("o_auth", cx));
    redraw(v, &h);
    let first = h.read_with(v, |h, _| {
        h.open
            .as_ref()
            .and_then(|o| o.popup.as_ref())
            .map(|p| p.card.id.clone())
    });
    hold(v, &h, &o, vec![held("k2", &first.expect("a card"))]);
    assert!(v.debug_bounds("home-card").is_none());
    wait(v, &h, &o, ARM_MS);
    assert!(v.debug_bounds("home-undo").is_some(), "Undo is there");
}
