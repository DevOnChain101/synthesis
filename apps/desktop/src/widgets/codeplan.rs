//! What a fenced block of a model message offers, decided once for every view that draws one (the TUI view's
//! `widgets::codeblock`, the Super Agent's `superagent::code`): which block gets Run, what Copy and Run take, what
//! is shown, and the Copy state. Colours and layout are the drawer's. The classification and the rules for running
//! are pure (`synthesis_view::codeblock`); the owner decides what a Run click does.

use std::time::{Duration, Instant};

use gpui::{AnyElement, App, ClickEvent, ClipboardItem, ElementId, SharedString, Window};
use synthesis_view::codeblock::{self as cb, Block, Kind, Seg};
use synthesis_view::toolview::Tone;

use super::chrome::OnClick;

use cb::MAX_LINES;

/// The pointer entered (`true`) or left a button.
pub type OnHover = Box<dyn Fn(&bool, &mut gpui::Window, &mut gpui::App)>;

/// The Run button of a command section: its label (a second click asks for a different one), and the handler.
pub struct RunUi {
    pub label: SharedString,
    /// The label asks for a deliberate second click.
    pub warn: bool,
    pub on_click: OnClick,
    /// The pointer entered (`true`) or left the button: the gate wants it resting before a click counts.
    pub on_hover: Option<OnHover>,
}

/// Whether `segs` holds a fenced block at all (a message without one keeps its plain markdown).
pub fn has_blocks(segs: &[Seg]) -> bool {
    segs.iter().any(|s| matches!(s, Seg::Block(_)))
}

/// What the Run button shows for the label the owner gave it (the gate's `Need::label` when armed).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RunLook {
    /// The approval text, shown as a chip beside the button and as its tooltip.
    pub chip: Option<SharedString>,
    pub armed: bool,
    pub off: bool,
}

const RUN_LABEL: &str = "Run in terminal";

pub(crate) fn run_look(label: &SharedString) -> RunLook {
    let off = label.starts_with("Run unavailable");
    let armed = !off && label.as_ref() != RUN_LABEL;
    RunLook {
        chip: armed.then(|| label.clone()),
        armed,
        off,
    }
}

/// Said instead of the buttons of a block with hidden characters.
pub(crate) const HIDDEN_NOTE: &str = "hidden characters: shown escaped, not copied or run";

/// One block, decided.
pub(crate) struct Plan {
    /// The block's element id; its buttons are `{id}-run` and `{id}-copy`.
    pub id: SharedString,
    pub kind: Kind,
    pub lang: String,
    /// The header: the language or kind, and why Run is off or that the content is untrusted.
    pub head: String,
    pub hidden: bool,
    pub run: Option<RunUi>,
    /// What Copy takes (`None`: no Copy, the block is still open or holds hidden characters).
    pub copy: Option<String>,
    /// The drawn lines with their tone (diffs), at most `MAX_LINES`.
    pub lines: Vec<(Tone, String)>,
    /// Lines left out of `lines`.
    pub more: usize,
    /// The text as written, when it differs from the command shown.
    pub as_written: Vec<String>,
    /// A lone command is one row: the command left, the buttons right, no header.
    pub inline: bool,
}

fn plan(
    id: SharedString,
    b: &Block,
    tainted: bool,
    run: &mut dyn FnMut(&Block, &str) -> Option<RunUi>,
) -> Plan {
    let cmd = (b.kind == Kind::Command && b.closed && !b.hidden)
        .then(|| cb::command_text(&b.lang, &b.body));
    // a block longer than what is drawn, or with a tab, is Copy only
    let refusal = cmd.as_deref().and_then(|c| cb::run_refusal(b, c));
    let run = cmd
        .as_deref()
        .filter(|_| refusal.is_none())
        .and_then(|c| run(b, c));
    // the label is model text too
    let head = if b.lang.is_empty() {
        b.kind.label().to_string()
    } else {
        cb::escape_invisible(&b.lang)
    };
    let head = match (refusal, tainted && b.kind == Kind::Command) {
        (Some(why), _) => format!("{head} \u{b7} Run off: {why}"),
        (None, true) => format!("{head} \u{b7} based on web/untrusted content"),
        _ => head,
    };
    let copy = (!b.hidden && b.closed).then(|| cmd.clone().unwrap_or_else(|| b.body.clone()));
    // a command shows exactly what Copy and Run take (prompts stripped); the text as written follows, dimmed
    let shown = if b.hidden {
        cb::escape_invisible(&b.body)
    } else {
        cmd.clone().unwrap_or_else(|| b.body.clone())
    };
    let as_written: Vec<String> = cmd
        .as_ref()
        .filter(|c| c.as_str() != b.body.trim_end())
        .map(|_| b.body.lines().take(MAX_LINES).map(String::from).collect())
        .unwrap_or_default();
    let differs = cmd
        .as_ref()
        .is_some_and(|c| c.as_str() != b.body.trim_end());
    let all: Vec<&str> = shown.lines().collect();
    let more = all.len().saturating_sub(MAX_LINES);
    let tones: Vec<_> = if b.kind == Kind::Diff && !b.hidden {
        cb::diff_tones(&shown)
    } else {
        all.iter().map(|l| (Tone::Text, *l)).collect()
    };
    let inline = b.kind == Kind::Command
        && !b.hidden
        && refusal.is_none()
        && !tainted
        && !differs
        && all.len() == 1;
    Plan {
        id,
        kind: b.kind,
        lang: b.lang.clone(),
        head,
        hidden: b.hidden,
        run,
        copy,
        lines: tones
            .into_iter()
            .take(MAX_LINES)
            .map(|(t, l)| (t, l.to_string()))
            .collect(),
        more,
        as_written,
        inline,
    }
}

/// The message's parts in order: `prose(i, markdown)` draws a stretch of prose (the owner's markdown, with its own
/// link and image rules), `run(i, block, command)` gives the Run button of a complete command block (or `None`),
/// `draw` draws a decided block.
pub(crate) fn parts(
    id: &str,
    segs: &[Seg],
    tainted: bool,
    prose: &mut dyn FnMut(usize, String) -> AnyElement,
    run: &mut dyn FnMut(usize, &Block, &str) -> Option<RunUi>,
    draw: &dyn Fn(Plan) -> AnyElement,
) -> Vec<AnyElement> {
    segs.iter()
        .enumerate()
        .map(|(i, s)| match s {
            Seg::Prose(p) => prose(i, p.clone()),
            Seg::Block(b) => draw(plan(
                SharedString::from(format!("{id}-b{i}")),
                b,
                tainted,
                &mut |b, c| run(i, b, c),
            )),
        })
        .collect()
}

/// How long the Copy icon stays a check.
const COPIED_MS: u64 = 1500;

/// The state of a Copy button: whether it just copied, and its click (writes `text`, shows the check, resets).
pub(crate) fn copy_state(
    id: &SharedString,
    text: String,
    window: &mut Window,
    cx: &mut App,
) -> (bool, impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) {
    let at = window.use_keyed_state(
        ElementId::from(SharedString::from(format!("{id}-at"))),
        cx,
        |_, _| None::<Instant>,
    );
    let copied = at
        .read(cx)
        .is_some_and(|t| t.elapsed() < Duration::from_millis(COPIED_MS));
    let click = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        at.update(cx, |a, cx| {
            *a = Some(Instant::now());
            cx.notify();
        });
        let at = at.clone();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(COPIED_MS + 50))
                    .await;
                at.update(cx, |_, cx| cx.notify());
            })
            .detach();
    };
    (copied, click)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invisible_characters_in_a_language_label_are_shown() {
        let segs = cb::split("```ru\u{202e}st\nx\n```\n");
        let Seg::Block(b) = &segs[0] else {
            panic!("a block");
        };
        let p = plan("id".into(), b, false, &mut |_, _| None);
        assert_eq!(p.head, "ru\\u{202e}st");
    }
}
