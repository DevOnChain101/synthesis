//! The fenced blocks of an assistant message in the chat: the surface side of `session::run`, which decides what
//! Run says and whether a click counts. Copy is the widget's own; here an approved command goes to the person's
//! shell. The terminal's output never goes back to the engine.

use gpui::{AnyElement, ClickEvent, Context, IntoElement as _, WeakEntity};
use synthesis_view::codeblock::{self as cb, Press};

use super::{ChatTab, TuiView, WantTerminal, chat};
use crate::session::run::{self, Button};
use crate::widgets::codeblock::{self as ui, RunUi};

impl TuiView {
    /// The transcript was drawn with this scroll offset, height and row count.
    pub(super) fn note_chat_shape(&self, at: f32, max: f32, rows: usize) {
        self.run.layout(at, max, rows, self.centre_w);
    }

    /// An assistant message: its prose as markdown and each fenced block as its own section. `None` when the text
    /// has no fenced block (it keeps its plain markdown). `tainted`: the message follows web, browser or MCP
    /// content, so every command asks twice.
    pub(super) fn assistant_blocks(
        &self,
        idx: usize,
        text: &str,
        streaming: bool,
        tainted: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let segs = cb::split(text);
        if !ui::has_blocks(&segs) {
            return None;
        }
        let mut prose = |i: usize, s: String| {
            chat::AssistantMd::new(gpui::SharedString::from(format!("assistant-{idx}-{i}")), s)
                .into_any_element()
        };
        let mut run = self.runner(cx.weak_entity(), (streaming, tainted, true), cx);
        Some(
            ui::message(
                &format!("assistant-{idx}"),
                &segs,
                tainted,
                &mut prose,
                &mut run,
            )
            .into_any_element(),
        )
    }

    /// The Run button of each command block, with the click handlers bound to the view `this` (which owns the shell
    /// and the gate).
    fn runner<'a>(
        &'a self,
        this: WeakEntity<Self>,
        flags: (bool, bool, bool),
        cx: &gpui::App,
    ) -> impl FnMut(usize, &cb::Block, &str) -> Option<RunUi> + use<'a> {
        let (streaming, tainted, _) = flags;
        let now = self.run.now();
        let blocked = run::blocked(self.live.as_ref().map(|l| &l.live));
        let bracketed = self.term.as_ref().and_then(|p| p.read(cx).bracketed());
        move |_: usize, b: &cb::Block, cmd: &str| {
            let k = cb::key(cmd);
            let button = self
                .run
                .button(b, cmd, (streaming, tainted), blocked, bracketed, now);
            let (label, warn) = match button {
                Button::Off(label) => {
                    return Some(RunUi {
                        label: label.into(),
                        warn: false,
                        on_click: Box::new(|_, _, _| {}),
                        on_hover: None,
                    });
                }
                Button::On { label, warn } => (label, warn),
            };
            let (cmd, block) = (cmd.to_string(), b.clone());
            let (click, hover) = (this.clone(), this.clone());
            Some(RunUi {
                label: label.into(),
                warn,
                on_click: Box::new(move |ev, _, cx| {
                    click
                        .update(cx, |t, cx| t.run_command(&block, &cmd, flags, ev, cx))
                        .ok();
                }),
                on_hover: Some(Box::new(move |on, _, cx| {
                    hover.update(cx, |t, _| t.run.hovered(k, *on)).ok();
                })),
            })
        }
    }

    /// A click on Run of a command block (the gate decides; see `session::run`).
    fn run_command(
        &mut self,
        block: &cb::Block,
        cmd: &str,
        flags: (bool, bool, bool),
        ev: &ClickEvent,
        cx: &mut Context<Self>,
    ) {
        let live = self.live.as_ref().map(|l| &l.live);
        match self.run.press(live, block, cmd, flags, ev) {
            Press::Run => self.send_to_terminal(cmd.to_string(), cx),
            Press::Confirm(_) => cx.notify(),
            Press::Ignored => {}
        }
    }

    /// Shows the Terminal (the tab here, the sidebar pane when embedded) and types `cmd` into the current shell.
    fn send_to_terminal(&mut self, cmd: String, cx: &mut Context<Self>) {
        if self.embed.is_some() {
            self.embed_side(Some(ChatTab::Terminal), cx);
            cx.emit(WantTerminal);
        } else {
            self.select_tab(ChatTab::Terminal, cx);
        }
        let pane = self.ensure_term(cx);
        if !pane.read(cx).tried || pane.read(cx).tabs().is_empty() {
            self.term_new(cx);
        }
        pane.update(cx, |p, cx| p.run(cmd, cx));
    }

    /// The host's transcript was drawn with this scroll offset, height, row count and width (see `Gate::layout`).
    pub(crate) fn embed_note_shape(&self, at: f32, max: f32, rows: usize, width: f32) {
        self.run.layout(at, max, rows, width);
    }

    /// The Run button of each command block for a drawer outside this view (the Super Agent chats): the same gate
    /// and builder as [`TuiView::assistant_blocks`]. `quiet` false (the owner's turn runs, its reply streams) keeps
    /// every click from counting, whatever the session's chat does.
    pub(crate) fn embed_runner<'a>(
        this: &'a gpui::Entity<TuiView>,
        flags: (bool, bool, bool),
        cx: &'a gpui::App,
    ) -> impl FnMut(usize, &cb::Block, &str) -> Option<RunUi> + 'a {
        this.read(cx).runner(this.downgrade(), flags, cx)
    }
}

#[cfg(test)]
mod tests {
    /// Run reaches a shell from one place only (the click handler through the gate), and nothing here hands
    /// terminal output or the command to the engine.
    #[test]
    fn a_command_reaches_the_shell_only_through_the_click_and_never_the_engine() {
        let me = include_str!("run_block.rs");
        let code = &me[..me.find("#[cfg(test)]").unwrap()];
        assert_eq!(code.matches("self.send_to_terminal(").count(), 1);
        assert_eq!(code.matches("p.run(cmd, cx)").count(), 1);
        assert_eq!(code.matches("self.run.press(").count(), 1);
        let rules = include_str!("../session/run.rs");
        let rules = &rules[..rules.find("#[cfg(test)]").unwrap()];
        assert_eq!(rules.matches("gate.borrow_mut().press(").count(), 1);
        for banned in [
            "UiMsg",
            "submit",
            "harness",
            "read_from_clipboard",
            "engine.send",
        ] {
            assert!(!code.contains(banned), "{banned}");
            assert!(!rules.contains(banned), "session/run.rs: {banned}");
        }
        for (name, src) in [
            ("chat.rs", include_str!("chat.rs")),
            ("driver.rs", include_str!("driver.rs")),
            ("tabs.rs", include_str!("tabs.rs")),
            ("mod.rs", include_str!("mod.rs")),
            ("term_pane.rs", include_str!("term_pane.rs")),
        ] {
            assert!(
                !src.contains("send_to_terminal(") && !src.contains(".run_command("),
                "{name}"
            );
        }
    }
}
