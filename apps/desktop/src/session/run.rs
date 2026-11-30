//! Run in terminal of a fenced command block, decided in one place: whether a block gets Run, what the button
//! says, and whether a click counts (a real click through `codeblock::Gate`: armed after the block is drawn
//! whole, a second click for a multi-line or risky command). The surface only draws it and, on `Press::Run`,
//! types the command into the person's shell.

use std::cell::RefCell;
use std::hash::{Hash as _, Hasher as _};
use std::time::Instant;

use gpui::ClickEvent;
use synthesis_view::codeblock::{self as cb, Gate, Need, Press};
use synthesis_view::convo::Item;

use crate::live::Live;

/// Why Run cannot open a shell for this session (`None`: it can).
pub(crate) fn blocked(live: Option<&Live>) -> Option<&'static str> {
    let Some(e) = live.and_then(|l| l.engine.as_ref()) else {
        return Some("session starting");
    };
    (e.is_remote() && !(e.remote_distro.is_some() && e.remote_cwd.is_some()))
        .then_some("no shell for this engine")
}

/// Nothing streams anywhere in the chat and no turn runs.
fn quiet(live: Option<&Live>) -> bool {
    live.is_some_and(|l| {
        let c = &l.view.convo;
        !c.running
            && !c.items.iter().any(|i| {
                matches!(
                    i,
                    Item::Assistant {
                        streaming: true,
                        ..
                    }
                )
            })
    })
}

/// How a block's Run button reads.
pub(crate) enum Button {
    /// It cannot run; the label says why and a click does nothing.
    Off(String),
    On {
        label: String,
        warn: bool,
    },
}

/// The gate of one surface and its clock.
pub(crate) struct RunGate {
    gate: RefCell<Gate>,
    /// Origin of the gate's clock.
    epoch: Instant,
}

impl Default for RunGate {
    fn default() -> Self {
        Self {
            gate: Default::default(),
            epoch: Instant::now(),
        }
    }
}

impl RunGate {
    pub fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// The transcript was drawn with this scroll offset, height, row count and width (see `Gate::layout`).
    pub fn layout(&self, at: f32, max: f32, rows: usize, width: f32) {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (
            at.round() as i64,
            max.round() as i64,
            rows,
            width.round() as i64,
        )
            .hash(&mut h);
        self.gate.borrow_mut().layout(h.finish(), self.now());
    }

    /// Cancels a pending Run approval (it never approves).
    pub fn cancel(&self) {
        self.gate.borrow_mut().cancel();
    }

    pub fn hovered(&self, key: u64, on: bool) {
        let now = self.now();
        self.gate.borrow_mut().hovered(key, on, now);
    }

    /// The button of a block being drawn at `now`. `blocked`: see [`blocked`]; `bracketed`: what the current shell
    /// takes (`None`: unknown).
    pub fn button(
        &self,
        block: &cb::Block,
        cmd: &str,
        (streaming, tainted): (bool, bool),
        blocked: Option<&str>,
        bracketed: Option<bool>,
        now: u64,
    ) -> Button {
        let k = cb::key(cmd);
        self.gate
            .borrow_mut()
            .drawn(k, now, block.closed && !streaming);
        let off = |why: &str| Button::Off(format!("Run unavailable: {why}"));
        if let Some(why) = blocked {
            return off(why);
        }
        // a many-line command goes as one bracketed paste; a shell that does not take it gets Copy only
        if cmd.contains('\n') && bracketed == Some(false) {
            return off("this shell has no bracketed paste");
        }
        let need = self
            .gate
            .borrow()
            .confirming(k, now)
            .then_some(Need::of(cmd, tainted));
        Button::On {
            label: need.map_or("Run in terminal".into(), |n| n.label()),
            warn: need.is_some_and(Need::warn),
        }
    }

    /// A click on Run. `owner_quiet` false (the drawing owner's turn runs, its reply streams) keeps every click
    /// from counting, whatever the session's chat does.
    pub fn press(
        &self,
        live: Option<&Live>,
        block: &cb::Block,
        cmd: &str,
        (streaming, tainted, owner_quiet): (bool, bool, bool),
        ev: &ClickEvent,
    ) -> Press {
        let ctx = cb::Ctx {
            // a key press on a focused button, a double click and a touch long press are not a decision
            mouse: matches!(ev, ClickEvent::Mouse(_))
                && ev.standard_click()
                && ev.click_count() == 1,
            streaming,
            quiet: owner_quiet && quiet(live),
            tainted,
            runnable: blocked(live).is_none(),
        };
        let now = self.now();
        self.gate.borrow_mut().press(block, cmd, ctx, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_without_a_shell_or_bracketed_paste_has_no_run() {
        let g = RunGate::default();
        let segs = cb::split("```bash\na\nb\n```\n");
        let block = segs
            .iter()
            .find_map(|s| match s {
                cb::Seg::Block(b) => Some(b.clone()),
                _ => None,
            })
            .unwrap();
        let label = |blocked, bracketed| match g.button(
            &block,
            "a\nb",
            (false, false),
            blocked,
            bracketed,
            0,
        ) {
            Button::Off(l) => format!("off {l}"),
            Button::On { label, .. } => label,
        };
        assert_eq!(blocked(None), Some("session starting"));
        assert_eq!(
            label(blocked(None), None),
            "off Run unavailable: session starting"
        );
        assert!(label(None, Some(false)).contains("no bracketed paste"));
        assert_eq!(label(None, None), "Run in terminal");
    }
}
