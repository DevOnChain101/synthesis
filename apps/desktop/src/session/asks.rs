//! The keyboard and pointer rules of a waiting dialog: when it is armed for a bare Enter, what engages it, what a
//! key answers, and that it never shares the keyboard with a popover. The arming delay itself is `Live`'s.

use gpui::Keystroke;

use crate::live::{ARM_MS, Action, Dialog, DialogKind, Live};

/// The options a digit never picks before the person engaged the dialog.
fn broadens(key: &str) -> bool {
    matches!(key, "always" | "auto-mode" | "accept")
}

/// Plain Enter answers an engaged dialog; Cmd/Ctrl+Enter (send now) never does.
fn enter_answers(ctrl: bool, cmd: bool, answerable: bool) -> bool {
    answerable && !ctrl && !cmd
}

/// What a key did to the front dialog (it is consumed either way).
pub(crate) enum Pressed {
    /// Text went into a free-text answer or a picker's filter: the selection did not move.
    Typed,
    /// Anything else, with what the answer (if one was given) asks the surface to do.
    Moved(Option<Action>),
}

/// The dialog state of ONE surface (never moved with the session: a new surface draws the dialog before it arms).
#[derive(Default)]
pub(crate) struct Asks {
    /// Id of the agent request (approval, plan, question) whose first frame was drawn: Enter answers it.
    armed: String,
    /// A popover of an embedding composer is open.
    pub popover: bool,
}

impl Asks {
    /// A frame was drawn. The agent's own requests (approval, plan, question) are ready for Enter once their first
    /// frame is drawn with nothing typed in the prompt: while the dialog is up the keys do not reach the prompt, so
    /// an empty prompt means no Enter in flight was meant for it. With a draft in the prompt they stay locked until
    /// the person engages the dialog (arrow, Tab or click), so a stray Enter or digit meant for the draft can never
    /// approve a tool call. Digits stay locked for the broadening options ("always allow", auto mode) until the
    /// person touches the dialog (`engaged`).
    pub fn frame_drawn(&mut self, live: &Live, prompt_empty: bool) {
        if prompt_empty
            && let Some(d) = live.dialogs.first()
            && (matches!(
                d.kind,
                DialogKind::Approval(_) | DialogKind::Plan { .. } | DialogKind::Question { .. }
            ) || d.safe_default())
        {
            // a confirmation whose default only keeps things as they are is armed the same way: Enter then only
            // cancels
            self.armed = d.ready_id();
        } else if live.dialogs.is_empty() {
            // the next confirmation (same title) needs its own first frame
            self.armed.clear();
        }
    }

    /// `d` had its first frame with an empty prompt.
    pub fn ready(&self, d: &Dialog) -> bool {
        !self.armed.is_empty() && self.armed == d.ready_id()
    }

    /// A dialog and a popover (the host's, or the completion popup) are up together.
    pub fn collides(&self, live: &Live, completion: bool) -> bool {
        !live.dialogs.is_empty() && (self.popover || completion)
    }

    /// The popover goes and the front dialog starts over: nothing chosen, not engaged, armed again.
    pub fn start_over(&mut self, live: Option<&mut Live>, now: i64) {
        self.popover = false;
        self.armed.clear();
        if let Some(d) = live.and_then(|l| l.dialogs.first_mut()) {
            d.engaged = false;
            d.sel = 0;
            d.armed_until = d.armed_until.max(now + ARM_MS);
        }
    }

    /// A key while a dialog waits (the caller checked there is one and that it is on screen).
    pub fn key(
        &self,
        live: &mut Live,
        ks: &Keystroke,
        clipboard: impl FnOnce() -> Option<String>,
        now: i64,
    ) -> Pressed {
        let key = ks.key.as_str();
        let (ctrl, shift) = (ks.modifiers.control, ks.modifiers.shift);
        let cmd = ks.modifiers.platform || ks.modifiers.alt;
        let digit = key.len() == 1 && key.as_bytes()[0].is_ascii_digit() && key != "0";
        let mut out = None;
        if live.typing_other() {
            // the free-text "Other" answer of a question
            match key {
                "enter" if enter_answers(ctrl, cmd, true) => live.commit_other(),
                "escape" => {
                    live.reject();
                }
                "backspace" => live.backspace_other(),
                "v" if ctrl || ks.modifiers.platform => {
                    let t = clipboard().unwrap_or_default();
                    live.type_other(t.lines().next().unwrap_or(""));
                }
                _ if !ctrl && !cmd && ks.key_char.is_some() => {
                    live.type_other(ks.key_char.as_deref().unwrap_or(""));
                }
                _ => {}
            }
            return Pressed::Typed;
        }
        // the model picker filters as you type (model ids hold digits, so they are text there)
        if !ctrl && !cmd && (key == "backspace" || ks.key_char.is_some()) {
            let typed = ks.key_char.as_deref().filter(|_| key != "backspace");
            if live.clean_key(typed, key == "backspace", now)
                || live.model_filter_key(typed, key == "backspace")
            {
                return Pressed::Typed;
            }
        }
        let Some(front) = live.dialogs.first() else {
            return Pressed::Typed;
        };
        // drawn once, nothing typed ahead (see `frame_drawn`): Enter answers, digits answer except the broadening
        // options
        let ready = self.ready(front);
        // on a safe-default confirmation only the default (option 1) is ready; the dangerous options need the
        // person's engagement
        let safe_confirm = front.safe_default();
        match key {
            // while the delay runs a dialog that just appeared takes no arrow meant for what was there
            // before it (an arrow would engage it, and a later Enter answer the row it moved to)
            "up" | "down" | "tab" if now < front.armed_until => {}
            "up" => live.move_sel(false),
            "down" => live.move_sel(true),
            "tab" => live.move_sel(!shift),
            // Enter and digits answer only a dialog the person has engaged (arrows, Tab, a click); before
            // that they are swallowed (they were meant for the prompt) and the footer says how to choose
            "enter" if enter_answers(ctrl, cmd, live.dialogs[0].answerable() || ready) => {
                let sel = live.dialogs[0].sel;
                out = live.pick(sel, now);
            }
            "escape" => out = live.reject(),
            "c" if ctrl => out = live.reject(),
            _ if digit
                && !ctrl
                && !cmd
                && (live.dialogs[0].answerable()
                    || (ready
                        && if safe_confirm {
                            key == "1"
                        } else {
                            !live.dialogs[0]
                                .options
                                .get(usize::from(key.as_bytes()[0] - b'1'))
                                .is_some_and(|(k, _)| broadens(k))
                        })) =>
            {
                out = live.pick(usize::from(key.as_bytes()[0] - b'1'), now);
            }
            _ => {}
        }
        Pressed::Moved(out.and_then(|k| live.answer(&k, now)))
    }
}

/// A press on the dialog panel engages it (Enter and digits answer from then on). False: no dialog.
pub(crate) fn engage(live: &mut Live) -> bool {
    live.dialogs.first_mut().map(|d| d.engaged = true).is_some()
}

/// A click on option `i` of the front dialog.
pub(crate) fn click(live: &mut Live, i: usize, now: i64) -> Option<Action> {
    live.pick(i, now).and_then(|k| live.answer(&k, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asking() -> Live {
        let mut l = Live::new();
        l.dialogs.push(Dialog {
            kind: DialogKind::Plan {
                id: "p".into(),
                plan: String::new(),
            },
            options: vec![
                ("once".into(), "once".into()),
                ("always".into(), "always".into()),
            ],
            sel: 0,
            armed_until: 0,
            engaged: false,
        });
        l
    }

    fn press(a: &Asks, l: &mut Live, k: &'static str) {
        a.key(l, &Keystroke::parse(k).unwrap(), || None, 10);
    }

    #[test]
    fn cmd_or_ctrl_enter_never_answers_a_dialog() {
        assert!(enter_answers(false, false, true));
        assert!(!enter_answers(true, false, true));
        assert!(!enter_answers(false, true, true));
        assert!(!enter_answers(false, false, false));
    }

    #[test]
    fn a_dialog_nobody_saw_or_drawn_over_a_draft_takes_no_enter_or_digit() {
        let mut l = asking();
        let mut a = Asks::default();
        press(&a, &mut l, "enter");
        press(&a, &mut l, "1");
        a.frame_drawn(&l, false);
        press(&a, &mut l, "enter");
        press(&a, &mut l, "1");
        assert_eq!(l.dialogs.len(), 1);
        // drawn with an empty prompt: still no digit for a broadening option
        a.frame_drawn(&l, true);
        assert!(a.ready(&l.dialogs[0]));
        press(&a, &mut l, "2");
        assert_eq!(l.dialogs.len(), 1);
    }

    #[test]
    fn a_dialog_that_just_arrived_takes_no_arrow_while_its_delay_runs() {
        let mut l = asking();
        l.dialogs[0].armed_until = 400;
        let a = Asks::default();
        for k in ["down", "up", "tab"] {
            press(&a, &mut l, k);
        }
        press(&a, &mut l, "enter");
        let d = &l.dialogs[0];
        assert_eq!((d.sel, d.engaged), (0, false));
        a.key(&mut l, &Keystroke::parse("down").unwrap(), || None, 400);
        assert_eq!((l.dialogs[0].sel, l.dialogs[0].engaged), (1, true));
    }

    #[test]
    fn a_popover_beside_a_dialog_starts_it_over() {
        let mut l = asking();
        let mut a = Asks::default();
        a.frame_drawn(&l, true);
        a.popover = true;
        assert!(a.collides(&l, false));
        assert!(engage(&mut l));
        l.dialogs[0].sel = 1;
        a.start_over(Some(&mut l), 100);
        let d = &l.dialogs[0];
        assert!(!a.popover && !a.ready(d) && !d.engaged);
        assert_eq!((d.sel, d.armed_until), (0, 100 + ARM_MS));
    }
}
