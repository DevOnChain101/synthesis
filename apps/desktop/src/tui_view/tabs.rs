//! The centre panel's tabs next to the chat (`cli.html` `.bottomtabs`): diff, terminal, browser and file
//! explorer, on the live session. All read-only, none is a terminal and none writes anything.
//!
//! - diff: the files this session changed with `+N -N`, each opening to its syntax-coloured diff;
//! - terminal: the command history (from `process.*` / `tool.*` events): command, exit code, duration, output
//!   tail, running state;
//! - browser: the page, the saved `browser.frame` screenshots (latest and history) and the browser calls;
//! - file explorer: the project tree (git's file list in a trusted folder, a plain walk without git otherwise, directories open on demand, changed files
//!   marked) and a read-only text preview of the selected file (size and line caps, no secret files).
//!
//! What is open or selected lives in a [`TabState`] kept per session, so switching sessions and back finds the
//! tabs as they were.

use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use gpui::{
    Context, Div, InteractiveElement as _, IntoElement as _, Keystroke, ParentElement as _,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::*, px,
};
use gpui_component::text::TextView;
use synthesis_cli_ui_render::theme as t;
use synthesis_view::project::{self, tree};

use super::explorer_tree::Scanned;
use super::panels::{OnClick, dim, icon, strong, text};
use super::{ChatTab, TuiView, WantPane};
use crate::live::NoticeKind;
use crate::theme::hsla;
use crate::widgets::chrome::with_alpha;
use crate::widgets::codeblock::icon_btn;
use crate::widgets::panes::{self, note};

/// Bytes of a file the preview reads at most, and the lines it draws.
pub const PREVIEW_BYTES: usize = 256 * 1024;
pub const PREVIEW_LINES: usize = 2000;

/// A file read for the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub path: String,
    pub body: Result<PreviewText, String>,
    /// The text holds what looks like a secret (the check diffs are withheld by).
    pub secretish: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewText {
    pub lines: Vec<String>,
    /// Size of the file on disk.
    pub size: u64,
    /// Only the start is shown (the byte or line cap).
    pub cut: bool,
}

/// Reads `rel` (a path of the project tree) under `root` for the preview. Refuses what must not be shown: a
/// path that leaves the folder (`..`, an absolute path, a link out of it), a secret file (`workspace` is the
/// folder the user's deny patterns are written for), a file that is not regular, binary content. On unix the file
/// that was checked is opened with no link followed and without blocking (as the engine opens it). Reads at most [`PREVIEW_BYTES`] and shows at most [`PREVIEW_LINES`] lines.
pub fn read_preview(
    root: &Path,
    workspace: &Path,
    rel: &str,
    secrets: &synthesis_core::secret_policy::SecretPolicy,
) -> Result<PreviewText, String> {
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("not a path inside the project".into());
    }
    let full = root.join(p);
    // a link that leaves the folder is not followed
    let (real_root, real) = (
        std::fs::canonicalize(root).map_err(|e| e.to_string())?,
        std::fs::canonicalize(&full).map_err(|e| e.to_string())?,
    );
    if !real.starts_with(&real_root) {
        return Err("the file is outside the project folder".into());
    }
    let real_workspace = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.into());
    if secrets.is_secret_shaped_in(&real, &real_workspace)
        || secrets.is_secret_shaped_in(&full, workspace)
    {
        return Err("a secret file (keys, .env, credentials) is not shown".into());
    }
    // looked at before it is opened: a pipe is never opened, even to look
    if !std::fs::symlink_metadata(&real)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("not a regular file".into());
    }
    #[cfg(unix)]
    let file = {
        let inner = real.strip_prefix(&real_root).map_err(|e| e.to_string())?;
        synthesis_app::engine_fs::open_beneath(&real_root, inner)
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(&real);
    let file = file.map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let mut buf = Vec::new();
    file.take(PREVIEW_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let cut_bytes = buf.len() > PREVIEW_BYTES;
    buf.truncate(PREVIEW_BYTES);
    if buf[..buf.len().min(8192)].contains(&0) {
        return Err(format!("binary file ({} bytes)", meta.len()));
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text
        .lines()
        .map(synthesis_harness::sanitize_content_line)
        .collect();
    let cut_lines = lines.len() > PREVIEW_LINES;
    lines.truncate(PREVIEW_LINES);
    Ok(PreviewText {
        lines,
        size: meta.len(),
        cut: cut_bytes || cut_lines,
    })
}

/// What the tabs keep for one session.
#[derive(Default)]
pub struct TabState {
    pub tab: ChatTab,
    /// Changed files whose diff is expanded; the newest file opens once by itself.
    pub diff_open: HashSet<String>,
    pub diff_init: bool,
    /// The saved browser frame shown (`None`: the latest).
    pub frame: Option<usize>,
    /// Commands (by id) of the terminal tab shown whole instead of their last 5 lines.
    pub term_open: HashSet<String>,
    /// Background processes the person stopped with Kill.
    pub killed: HashSet<String>,
    /// What the terminal tab showed last (commands, output lines, running): a change scrolls to the newest.
    pub term_sig: (usize, usize, usize),
    /// Directories of the file explorer that are open; changed files' parents open by themselves once.
    pub tree_open: HashSet<String>,
    pub tree_init: bool,
    pub tree_sel: Option<String>,
    /// Where the tree and the search results are scrolled to.
    pub tree_scroll: gpui::UniformListScrollHandle,
    pub find_scroll: gpui::UniformListScrollHandle,
    /// A Markdown file shows as its source instead of formatted.
    pub md_raw: bool,
    /// When Copy last copied the file (its icon is a check for 1.5 s).
    pub copied_at: Option<std::time::Instant>,
    pub preview: Option<Preview>,
    /// Git side of the explorer: file/diff switch and the diff of the selected file.
    pub egit: super::explorer_git::State,
    /// The Source Control section of the explorer.
    pub scm: super::scm_view::State,
    /// The transcript of this sub-agent shows beside the chat (`AgentPanes::subs` id).
    pub sub: Option<String>,
    /// Text (anchor and head, line and char) selected in the preview; a drag is in progress; the right-click menu's spot.
    pub sel: Option<super::filesel::Sel>,
    /// Window x of the preview's lines (last frame), to turn a pointer x into a column.
    pub lines_x: std::rc::Rc<std::cell::Cell<f32>>,
    pub sel_drag: bool,
    pub menu: Option<gpui::Point<gpui::Pixels>>,
    /// Quotes waiting for the next prompt (shown as chips under the input).
    pub quotes: Vec<super::quote::Quote>,
    /// Cmd/Ctrl+A in the chat: the whole conversation is selected (the list is virtual, so it is a flag, not
    /// painted text); the right-click menu of the chat.
    pub chat_all: bool,
    pub chat_menu: Option<super::chat_sel::ChatMenu>,
    /// The Browser tab's live page view (view only).
    pub bv: super::browser_view::BrowserPane,
}

impl TabState {
    /// `/clear`: what the diff, terminal and browser tabs remembered about the old conversation goes. The
    /// file explorer (the folder, not the conversation), the selected tab and the processes stay.
    pub(super) fn clear_conversation(&mut self) {
        self.diff_open.clear();
        self.diff_init = false;
        self.frame = None;
        self.term_open.clear();
        self.term_sig = (0, 0, 0);
        self.sub = None;
    }
}

/// What a tab says while a session that is not open yet is previewed in the chat (the tabs read the OPEN
/// session's engine, so they would show another session's data): its own data needs the session opened.
pub fn preview_note(tab: ChatTab) -> &'static str {
    match tab {
        ChatTab::Diff => "Open this session (Enter) to see the files it changed.",
        ChatTab::Terminal => "Open this session (Enter) to see its commands.",
        ChatTab::Browser => "Open this session (Enter) to see its browser.",
        _ => "Open this session (Enter) to browse its files.",
    }
}

impl TuiView {
    /// A click or key on a tab. Files and Diff are for the person's own eyes (the agent never reads them), so
    /// they need no trust; the Trust dialog is `/trust ask`.
    pub(super) fn select_tab(&mut self, tab: ChatTab, cx: &mut Context<Self>) {
        self.ts.tab = tab;
        if tab == ChatTab::Terminal {
            let p = self.ensure_term(cx);
            p.update(cx, |p, cx| {
                p.shown = true;
                p.focus(cx);
            });
        } else if let Some(p) = &self.term {
            p.update(cx, |p, _| p.shown = false);
        }
        cx.notify();
    }

    /// Sets the tab and, when asked, what it shows (`/diff FILE`).
    pub(crate) fn show_tab(&mut self, tab: ChatTab, file: Option<String>, cx: &mut Context<Self>) {
        if self.embed.is_some() {
            // an embedded frame has no tab strip: its owner shows the pane in the sidebar
            cx.emit(WantPane(tab));
        } else {
            self.select_tab(tab, cx);
        }
        if let (ChatTab::Diff, Some(f)) = (tab, file) {
            let found = self.live.as_ref().and_then(|l| {
                l.live
                    .view
                    .panes
                    .files
                    .iter()
                    .find(|c| c.path == f || c.path.ends_with(&format!("/{f}")))
                    .map(|c| c.path.clone())
            });
            if let Some(p) = found {
                self.ts.diff_open.insert(p);
            }
            self.ts.diff_init = true;
        }
        cx.notify();
    }

    /// Per frame: the first look at a tab does its one-time setup (the newest changed file opens, the tree is
    /// read, its changed directories open). Cheap when nothing is due.
    pub(super) fn tabs_tick(&mut self, cx: &mut Context<Self>) {
        let Some(lu) = &self.live else { return };
        if self.previewing() {
            return;
        }
        let changes = lu.live.view.panes.files.len();
        if self.pane_on(ChatTab::Diff)
            && !self.ts.diff_init
            && let Some(f) = lu.live.view.panes.files.last()
        {
            let p = f.path.clone();
            self.ts.diff_open.insert(p);
            self.ts.diff_init = true;
        }
        if self.pane_on(ChatTab::Terminal) {
            self.term_tick(cx);
        }
        let Some(lu) = &self.live else { return };
        if self.pane_on(ChatTab::Terminal) {
            let c = &lu.live.view.panes.commands;
            let sig = (
                c.len(),
                c.iter().map(|c| c.tail.len()).sum(),
                c.iter()
                    .filter(|c| c.state == synthesis_view::agent::CmdState::Running)
                    .count(),
            );
            if sig != self.ts.term_sig {
                self.ts.term_sig = sig;
                self.log_scroll().scroll_to_bottom();
            }
        }
        if self.pane_on(ChatTab::Files) {
            // the plain listing of an untrusted folder gives way to the git one once it is trusted
            let stale = self.tree.for_cwd != lu.live.cwd
                || self.tree.at_changes != changes
                || self.tree.trusted != lu.live.trusted;
            if (self.tree.git.is_none() || stale) && !self.tree.loading {
                self.request_scan(cx);
            }
        }
    }

    /// The Browser tab shows the agent cursor and motion is on: the ring pulses and the cursor fades, so the
    /// window repaints every frame meanwhile.
    pub(super) fn pointer_animating(&self) -> bool {
        let Some(lu) = &self.live else { return false };
        self.pane_on(ChatTab::Browser)
            && lu.cfg.tui.motion
            && lu.live.view.panes.pointer.as_ref().is_some_and(|p| {
                p.ts.is_some_and(|ts| {
                    crate::live::now_ms() - ts < panes::POINTER_HOLD_MS + panes::POINTER_FADE_MS
                })
            })
    }

    /// The chat scrolls to the tool row `call_id` (the diff tab's "chat" button). Nothing if the row is gone.
    fn jump_to_tool(&mut self, call_id: &str, cx: &mut Context<Self>) {
        let Some(lu) = &self.live else { return };
        let at = lu.live.view.convo.items.iter().position(
            |i| matches!(i, synthesis_view::convo::Item::Tool { id, .. } if id == call_id),
        );
        match at {
            Some(anchor) => self.jump_to_item(anchor, cx),
            None => {
                self.ts.tab = ChatTab::Chat;
                cx.notify();
            }
        }
    }

    /// The Kill button of a running background process: the person's own stop of a process of THIS session
    /// (the terminal runtime refuses any other id); it is not a model tool call and needs no approval.
    fn kill_process(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(lu) = &mut self.live else { return };
        let Some(e) = lu.live.engine.clone() else {
            return;
        };
        match e.kill_process(id) {
            Ok(true) => {
                self.ts.killed.insert(id.to_string());
                lu.live.note_kind(
                    NoticeKind::Bookkeeping,
                    format!("process {id} stopped by you"),
                );
            }
            Ok(false) => lu
                .live
                .note(format!("{id} had already exited: nothing was sent"), false),
            Err(why) => lu.live.note(format!("could not stop {id}: {why}"), true),
        }
        lu.dirty = true;
        cx.notify();
    }

    /// Reads the project tree off the UI thread: the first level and the directories already opened (git
    /// read-only in a trusted folder, the disk alone in an untrusted one). Other directories are read when opened.
    pub fn request_scan(&mut self, cx: &mut Context<Self>) {
        if self.previewing() {
            return;
        }
        let Some(lu) = &self.live else { return };
        let cwd = lu.live.cwd.clone();
        let changes = lu.live.view.panes.files.len();
        if cwd.is_empty() {
            return;
        }
        // nothing of another folder's tree stays
        if !self.tree.for_cwd.is_empty() && self.tree.for_cwd != cwd {
            self.tree.reset();
        }
        let epoch = self.tree.begin();
        let (dir, env, trusted) = (PathBuf::from(&cwd), lu.cfg.env.clone(), lu.live.trusted);
        // WSL mode: the engine scans its own folder (a path of this machine would be the Windows view of it)
        let remote = lu.live.engine.clone().filter(|e| e.is_remote());
        let before = self.tree.git.clone();
        let job = cx.background_spawn(async move {
            let scanned = |git, root| (Scanned::new(git, before.as_ref()), root);
            let Some(e) = remote else {
                return scanned(tree::git_listing(&dir, &env, trusted), None);
            };
            match e
                .remote()
                .ok_or_else(|| "not a WSL engine".to_string())
                .and_then(|r| r.fs_list())
            {
                Ok((git, root)) => scanned(git, Some(root)),
                Err(why) => scanned(
                    tree::GitListing {
                        refused: Some(why),
                        ..Default::default()
                    },
                    None,
                ),
            }
        });
        cx.spawn(async move |this, cx| {
            let (mut scanned, root) = job.await;
            this.update(cx, |t, cx| {
                let now = t
                    .live
                    .as_ref()
                    .map(|l| l.live.cwd.clone())
                    .unwrap_or_default();
                let refused = scanned.git.refused.is_some();
                let auto_open = std::mem::take(&mut scanned.auto_open);
                let Some(changed) = t.tree.land(epoch, &now, scanned, cwd, changes, trusted) else {
                    return cx.notify();
                };
                if refused {
                    return cx.notify();
                }
                // the first look opens the parents of the changed files
                if !t.ts.tree_init {
                    t.ts.tree_open = auto_open.into_iter().collect();
                    t.ts.tree_init = true;
                }
                let force = std::mem::take(&mut t.tree.force) || changed;
                if force {
                    // a closed folder is read again when it is opened: its badges are of the old answer
                    let open = &t.ts.tree_open;
                    t.tree.dirs.retain(|d, _| d.is_empty() || open.contains(d));
                }
                match root {
                    Some(root) => {
                        t.tree.dirs.insert(
                            String::new(),
                            tree::DirState {
                                list: Some(std::sync::Arc::new(root)),
                                error: None,
                            },
                        );
                    }
                    None => t.load_dir(String::new(), force, cx),
                }
                for d in t.ts.tree_open.clone() {
                    t.load_dir(d, force, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A click on a file of the tree: select it and read it off the UI thread.
    pub(super) fn open_preview(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(lu) = &self.live else { return };
        let root = PathBuf::from(&lu.live.cwd);
        self.ts.tree_sel = Some(path.clone());
        self.ts.preview = None;
        (self.ts.sel, self.ts.menu) = (None, None);
        let (rel, for_diff) = (path.clone(), path.clone());
        let epoch = self.tree.epoch;
        let remote = lu.live.engine.clone().filter(|e| e.is_remote());
        let (secrets, workspace) = self.secrets();
        let job = cx.background_spawn(async move {
            let body = match remote {
                Some(e) => e
                    .remote()
                    .ok_or_else(|| "not a WSL engine".to_string())
                    .and_then(|r| r.fs_read(&rel))
                    .map(|(lines, size, cut)| PreviewText { lines, size, cut }),
                None => read_preview(&root, &workspace, &rel, &secrets),
            };
            let secretish = body
                .as_ref()
                .is_ok_and(|b| project::unless_secret(b.lines.clone()).is_err());
            (body, secretish)
        });
        cx.spawn(async move |this, cx| {
            let (body, secretish) = job.await;
            this.update(cx, |t, cx| {
                // a file read under another session's root is not this session's preview
                if t.tree.epoch == epoch && t.ts.tree_sel.as_deref() == Some(path.as_str()) {
                    t.ts.preview = Some(Preview {
                        path,
                        body,
                        secretish,
                    });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        self.request_file_diff(for_diff, cx);
        cx.notify();
    }

    /// The Refresh button: the tree of the ACTIVE session's folder is read again now (same epoch guard as every
    /// scan), and the file shown is read again. A scan already running is not doubled.
    pub(super) fn refresh_tree(&mut self, cx: &mut Context<Self>) {
        if self.previewing() || self.tree.loading {
            return;
        }
        // Refresh trusts no modification time
        self.tree.force = true;
        self.request_scan(cx);
        if self.ts.scm.open {
            self.request_scm(cx);
        }
        if let Some(sel) = self.ts.tree_sel.clone().filter(|p| self.is_file(p)) {
            self.open_preview(sel, cx);
        }
    }

    /// Whether `path` names a file (not a directory) of the tree shown.
    fn is_file(&self, path: &str) -> bool {
        self.tree.entry(path).is_some_and(|e| !e.dir)
    }

    /// The header of the tree column: the title (Refresh is in the viewer header).
    fn fx_header(&self) -> Div {
        div()
            .flex()
            .items_center()
            .px(px(10.))
            // as tall as the viewer header (22 px buttons + 2 * 7 padding + border), so the two rules align
            .h(px(37.))
            .border_b_1()
            .border_color(hsla(t::RULE))
            .child(
                div()
                    .flex_1()
                    .text_color(dim())
                    .child(if self.tree.loading {
                        "reading..."
                    } else {
                        "FILES"
                    }),
            )
    }

    /// Up/Down in the file explorer: the next visible row; a file opens its preview, a directory is only marked.
    pub(super) fn step_tree(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        if self.previewing() {
            return false;
        }
        if self.tree.git.is_none() {
            return false;
        }
        let vis = self.tree.visible(&self.ts.tree_open);
        let at = self.ts.tree_sel.as_deref().and_then(|p| vis.index_of(p));
        // the next entry that way (lines of text are stepped over)
        let next = match (at, down) {
            (None, _) => (0..vis.len()).find_map(|i| Some((i, vis.path(i)?))),
            (Some(a), true) => (a + 1..vis.len()).find_map(|i| Some((i, vis.path(i)?))),
            (Some(a), false) => (0..a).rev().find_map(|i| Some((i, vis.path(i)?))),
        };
        let Some((i, path)) = next else { return true };
        self.ts
            .tree_scroll
            .scroll_to_item(i, gpui::ScrollStrategy::Nearest);
        if self.is_file(&path) {
            self.open_preview(path, cx);
        } else {
            self.ts.tree_sel = Some(path);
            cx.notify();
        }
        true
    }

    /// Keys of the Files pane of an embedded view while it holds the focus, as in the TUI: Up/Down walk the tree,
    /// Enter opens the row (a file's preview rules, a folder expands), Cmd/Ctrl+A and +C act on the file shown, Esc
    /// gives the keys back to the composer. True: consumed.
    pub(super) fn files_key(
        &mut self,
        ks: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.pane_on(ChatTab::Files)
            || !self
                .files_focus
                .as_ref()
                .is_some_and(|f| f.is_focused(window))
        {
            return false;
        }
        let cmd = ks.modifiers.platform || ks.modifiers.control;
        match (ks.key.as_str(), cmd) {
            ("up" | "down", false) => return self.step_tree(ks.key == "down", cx),
            ("enter", false) => {
                if let Some(p) = self.ts.tree_sel.clone() {
                    self.activate_row(&p, cx);
                }
            }
            ("a", true) if !ks.modifiers.shift && self.shown_lines().is_some() => {
                self.select_all_file(cx)
            }
            ("c", true) if self.has_file_sel() => self.copy_selection(cx),
            ("escape", false) => {
                (self.ts.sel, self.ts.menu) = (None, None);
                if let Some(lu) = &self.live {
                    lu.prompt.update(cx, |s, cx| s.focus(window, cx));
                }
                cx.notify();
            }
            _ => return false,
        }
        true
    }

    /// Enter on a row of the tree: what a click does (a folder opens or closes, a file is read for the preview).
    fn activate_row(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(dir) = self.tree.entry(path).map(|e| e.dir) else {
            return;
        };
        if self.previewing() {
        } else if dir {
            self.toggle_dir(path, cx);
        } else {
            self.open_preview(path.to_string(), cx);
        }
    }

    /// A session that is not open is previewed in the chat: the tabs have nothing of it (see [`preview_note`]).
    pub(super) fn previewing(&self) -> bool {
        self.live.as_ref().is_some_and(|l| l.live.preview.is_some())
    }

    /// Whether the file explorer has read the tree (the offscreen shots wait for it).
    pub fn tree_loaded(&self) -> bool {
        self.tree.git.is_some() && !self.tree.loading && self.tree.reads.is_empty()
    }

    /// Selects `path` in the file explorer and reads it for the preview.
    pub fn select_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.open_preview(path.to_string(), cx);
    }

    /// The counters of the tab strip: changed files, commands, browser calls.
    pub(super) fn badge(&self, tab: ChatTab) -> Option<String> {
        if self.previewing() {
            return None;
        }
        let p = &self.live.as_ref()?.live.view.panes;
        let n = match tab {
            ChatTab::Diff => p.files.len(),
            ChatTab::Terminal => p.commands.len(),
            ChatTab::Browser => p.browser.len(),
            _ => 0,
        };
        (n > 0).then(|| n.to_string())
    }

    /// The body of tab `tab` (not the chat).
    pub(super) fn pane(&self, tab: ChatTab, cx: &mut Context<Self>) -> gpui::AnyElement {
        let empty;
        let live = match &self.live {
            Some(l) => &l.live,
            None => {
                empty = crate::live::Live::new();
                &empty
            }
        };
        let tz = self.live.as_ref().map_or(0, |l| l.cfg.tz_min);
        if self.previewing() && tab != ChatTab::Chat {
            return div()
                .debug_selector(|| "tab-pane".to_string())
                .flex_1()
                .min_h(px(0.))
                .p(px(14.))
                .child(note(preview_note(tab)))
                .into_any_element();
        }
        if tab == ChatTab::Browser
            && let Some(live) = self.browser_live(cx)
        {
            return live;
        }
        let inner = match tab {
            ChatTab::Chat => div(),
            ChatTab::Diff => {
                let toggle = |path: String| -> OnClick {
                    Box::new(cx.listener(move |this, _, _, cx| {
                        if !this.ts.diff_open.remove(&path) {
                            this.ts.diff_open.insert(path.clone());
                        }
                        cx.notify();
                    }))
                };
                let jump = |call: String| -> OnClick {
                    Box::new(cx.listener(move |this, _, _, cx| this.jump_to_tool(&call, cx)))
                };
                panes::diff(live, &self.ts.diff_open, &toggle, &jump)
            }
            ChatTab::Terminal => match self.term.clone() {
                Some(p) => return self.term_tab(&p, live, cx),
                None => self.agent_log(live, cx),
            },
            ChatTab::Browser => {
                let home = self.live.as_ref().map(|l| l.cfg.synthesis_home.clone());
                let pick = |i: usize| -> OnClick {
                    Box::new(cx.listener(move |this, _, _, cx| {
                        this.ts.frame = Some(i);
                        cx.notify();
                    }))
                };
                let motion = self.live.as_ref().is_none_or(|l| l.cfg.tui.motion);
                let still = panes::browser(
                    live,
                    self.ts.frame,
                    tz,
                    home.as_deref(),
                    &pick,
                    crate::live::now_ms(),
                    motion,
                );
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(self.browser_start_bar(cx))
                    .child(still)
            }
            ChatTab::Files => return self.files_tab(cx),
        };
        div()
            .id(("pane", tab as usize))
            .debug_selector(|| "tab-pane".to_string())
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.pane_scroll)
            .py(px(10.))
            .child(inner)
            .into_any_element()
    }

    /// The agent's commands, in a terminal's order (the body the Terminal tab had before it got shells).
    pub(super) fn agent_log(&self, live: &crate::live::Live, cx: &mut Context<Self>) -> Div {
        let toggle = |id: String| -> OnClick {
            Box::new(cx.listener(move |this, _, _, cx| {
                if !this.ts.term_open.remove(&id) {
                    this.ts.term_open.insert(id.clone());
                }
                cx.notify();
            }))
        };
        let kill = |id: String| -> OnClick {
            Box::new(cx.listener(move |this, _, _, cx| this.kill_process(&id, cx)))
        };
        panes::commands(
            live,
            &panes::TermView {
                open: &self.ts.term_open,
                killed: &self.ts.killed,
                toggle: &toggle,
                kill: &kill,
            },
        )
    }

    /// The Terminal tab: the strip (agent log, shells, +) over the shell, or over the agent's log.
    fn term_tab(
        &self,
        p: &gpui::Entity<super::term_pane::TermPane>,
        live: &crate::live::Live,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let none = self.embed.is_some() && p.read(cx).tabs().is_empty();
        let body = if none && !p.read(cx).agent {
            self.term_offer(cx)
        } else if p.read(cx).agent {
            div()
                .id(("pane", self.ts.tab as usize))
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(self.log_scroll())
                .child(self.agent_log(live, cx))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h(px(0.))
                .border_1()
                .border_color(hsla(t::BORDER))
                .rounded(px(8.))
                .overflow_hidden()
                .child(p.clone())
                .into_any_element()
        };
        div()
            .debug_selector(|| "tab-pane".to_string())
            .flex_1()
            .min_h(px(0.))
            .py(px(10.))
            .flex()
            .flex_col()
            .child(self.term_strip(p, cx))
            .child(body)
            .into_any_element()
    }

    /// An embedded view with no shell: one click starts it (none starts by itself).
    fn term_offer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.term_ask.is_some() {
            return div()
                .debug_selector(|| "term-pending".to_string())
                .child(note("The shell starts when the session is ready."))
                .into_any_element();
        }
        div()
            .flex()
            .child(
                div()
                    .id("term-start")
                    .debug_selector(|| "term-start".to_string())
                    .px(px(10.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(hsla(t::BORDER))
                    .text_size(px(12.5))
                    .text_color(strong())
                    .cursor_pointer()
                    .hover(|d| d.bg(with_alpha(hsla(t::TEXT_STRONG), 0.08)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.term_ask = Some(Some(this.keys_now(window, cx)));
                        cx.notify();
                    }))
                    .child("Start shell"),
            )
            .into_any_element()
    }

    /// `.fx`: the tree on the left (250px), the preview of the selected file on the right.
    fn files_tab(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let focus = self.files_focus.clone();
        let shell = |body: Div| {
            let mut d = div();
            // a pane of an embedded view takes the keys once it is clicked (see `files_key`)
            if let Some(f) = focus.clone() {
                d = d
                    .track_focus(&f)
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        window.focus(&f, cx)
                    });
            }
            d.debug_selector(|| "tab-pane".to_string())
                .flex_1()
                .min_h(px(0.))
                .my(px(10.))
                .border_1()
                .border_color(hsla(t::BORDER))
                .rounded(px(8.))
                .overflow_hidden()
                .child(body)
                .into_any_element()
        };
        let Some(g) = self.tree.git.as_ref() else {
            return shell(div().p(px(14.)).child(note(if self.tree.loading {
                "reading the project..."
            } else {
                "The project tree loads when this tab opens."
            })));
        };
        if let Some(n) = &g.refused {
            return shell(
                div()
                    .child(self.fx_header())
                    .child(div().p(px(14.)).child(note(n.clone()))),
            );
        }
        let tree = div()
            .w(px(250.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(hsla(t::RULE))
            .child(
                self.section_header(
                    "fx-files-head",
                    self.files_title(),
                    !self.ts.scm.files_shut,
                    cx,
                    |this, _, cx| this.toggle_files(cx),
                )
                .child(
                    icon_btn(
                        "fx-search".into(),
                        "search",
                        "Search file names".into(),
                        dim(),
                        None,
                    )
                    // the header under it opens and shuts the section
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.toggle_find(window, cx);
                    })),
                ),
            )
            .when(!self.ts.scm.files_shut, |d| d.child(self.tree_column(cx)))
            // owner-requested section (like VS Code): collapsed until opened
            .child(
                self.section_header(
                    "fx-scm-head",
                    self.scm_title(),
                    self.ts.scm.open,
                    cx,
                    |this, window, cx| this.toggle_scm(window, cx),
                )
                .border_t_1(),
            )
            .when(self.ts.scm.open, |d| {
                d.child(
                    div()
                        .id("fx-scm")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .child(self.scm_body(cx)),
                )
            });
        let body = div()
            .id("fx-body")
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .overflow_scroll()
            .child(self.viewer(cx));
        shell(div().size_full().flex().child(tree).child(body))
    }

    pub(super) fn preview_view(&self, cx: &mut Context<Self>) -> Div {
        let refresh = icon_btn(
            "fx-refresh".into(),
            "refresh",
            "Refresh".into(),
            dim(),
            None,
        )
        .on_click(cx.listener(|this, _, _, cx| this.refresh_tree(cx)));
        // no file open: the same header slot, Refresh where it sits with a file (Copy's place stays empty)
        let empty = |msg: &'static str, refresh: Stateful<Div>| {
            div()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(7.))
                        .border_b_1()
                        .border_color(hsla(t::RULE))
                        .child(refresh)
                        .child(div().flex_none().size(px(22.))),
                )
                .child(div().p(px(14.)).child(note(msg)))
        };
        let Some(sel) = &self.ts.tree_sel else {
            return empty("Select a file to preview it (read-only).", refresh);
        };
        let Some(p) = self.ts.preview.as_ref().filter(|p| &p.path == sel) else {
            return empty("reading...", refresh);
        };
        let head = |right: String| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(7.))
                .border_b_1()
                .border_color(hsla(t::RULE))
                .child(icon("file", 14., dim()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_color(strong())
                        .child(p.path.clone()),
                )
                .child(div().flex_none().text_color(dim()).child(right))
        };
        let copied = self
            .ts
            .copied_at
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500));
        let copy = icon_btn(
            "copy-file".into(),
            if copied { "check" } else { "copy" },
            if copied { "Copied" } else { "Copy" }.into(),
            if copied { hsla(t::SUCCESS) } else { dim() },
            None,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.ts.sel = None;
            this.copy_selection(cx);
            // no check mark for a copy that was refused
            this.ts.copied_at = this.withheld().is_none().then(std::time::Instant::now);
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1550))
                    .await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
        }));
        match &p.body {
            Err(why) => div()
                .child(head(String::new()).child(refresh))
                .child(div().p(px(14.)).child(note(why.clone()))),
            Ok(b) => {
                let n = b.lines.len();
                let w = super::filesel::gutter_w(n);
                let md = is_markdown(&p.path);
                let toggle = div()
                    .id("md-toggle")
                    .flex_none()
                    .px(px(6.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(hsla(t::BORDER))
                    .text_color(strong())
                    .cursor_pointer()
                    .child(if self.ts.md_raw { "rendered" } else { "raw" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ts.md_raw = !this.ts.md_raw;
                        (this.ts.sel, this.ts.menu) = (None, None);
                        cx.notify();
                    }));
                let info = format!("{n} lines \u{b7} {}", human_size(b.size));
                // added / edited / removed lines against HEAD, from the diff the viewer already reads
                let gut = self
                    .ts
                    .egit
                    .diff
                    .as_ref()
                    .filter(|(dp, _)| *dp == p.path)
                    .and_then(|(_, r)| r.as_ref().ok())
                    .map(|f| project::gutter::gutter(&f.lines))
                    .unwrap_or_default();
                if md && !self.ts.md_raw {
                    // formatted: the chat's own Markdown view (selectable text; no line-wise quote here, use raw)
                    let id = p
                        .path
                        .bytes()
                        .fold(0usize, |h, c| h.wrapping_mul(31) ^ c as usize);
                    return div()
                        .flex()
                        .flex_col()
                        .child(head(info).child(toggle).child(refresh))
                        .child(
                            div().p(px(14.)).text_color(text()).child(
                                TextView::markdown(("fx-md", id), b.lines.join("\n"))
                                    // selected text is copied by the view itself: none for a withheld file
                                    .selectable(self.withheld().is_none()),
                            ),
                        );
                }
                div()
                    .flex()
                    .flex_col()
                    .child(
                        head(info)
                            .when(md, |h| h.child(toggle))
                            .child(refresh)
                            .child(copy),
                    )
                    .child({
                        let x = self.ts.lines_x.clone();
                        div()
                            .py(px(6.))
                            .relative()
                            .text_size(px(super::filesel::FONT_PX))
                            .child(
                                gpui::canvas(
                                    move |b, _, _| x.set(f32::from(b.origin.x)),
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_full(),
                            )
                            .children(b.lines.iter().enumerate().map(|(i, l)| {
                                let shown = super::filesel::display(l);
                                // the selection is a background of the text itself: it follows the shaped glyphs
                                let mark =
                                    self.ts.sel.and_then(|s| s.span(i, l.chars().count())).map(
                                        |(a, z)| {
                                            (
                                                super::filesel::display_byte(l, a)
                                                    ..super::filesel::display_byte(l, z),
                                                gpui::HighlightStyle {
                                                    background_color: Some(hsla(t::SELECT_BG)),
                                                    ..Default::default()
                                                },
                                            )
                                        },
                                    );
                                div()
                                    .flex()
                                    .px(px(12.))
                                    .whitespace_nowrap()
                                    .cursor_text()
                                    // press, drag, release select the exact chars; double and triple click a word and a line
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        cx.listener(
                                            move |this, e: &gpui::MouseDownEvent, window, cx| {
                                                this.file_press(i, e, window, cx)
                                            },
                                        ),
                                    )
                                    .on_mouse_move(cx.listener(
                                        move |this, e: &gpui::MouseMoveEvent, window, cx| {
                                            this.file_drag(i, e, window, cx)
                                        },
                                    ))
                                    .on_mouse_up(
                                        gpui::MouseButton::Left,
                                        cx.listener(|this, _, _, _| this.ts.sel_drag = false),
                                    )
                                    .on_mouse_down(
                                        gpui::MouseButton::Right,
                                        cx.listener(
                                            move |this, e: &gpui::MouseDownEvent, window, cx| {
                                                this.file_menu_at(i, e, window, cx)
                                            },
                                        ),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .w(px(w))
                                            .flex_none()
                                            .pr(px(12.))
                                            .text_right()
                                            .text_color(dim())
                                            .children(
                                                gut.mark(i + 1)
                                                    .map(|m| panes::mark_bar(m).right(px(4.))),
                                            )
                                            // a deletion: a red line above this one (below the last line at the end)
                                            .children(
                                                gut.removed
                                                    .contains(&(i + 1))
                                                    .then(|| removed_line().top(px(-1.))),
                                            )
                                            .children(
                                                (i + 1 == n && gut.removed.contains(&(n + 1)))
                                                    .then(|| removed_line().bottom(px(-1.))),
                                            )
                                            .child((i + 1).to_string()),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .min_w(px(0.))
                                            .flex_1()
                                            .overflow_hidden()
                                            .text_color(text())
                                            .child({
                                                let shown =
                                                    if shown.is_empty() { " " } else { &shown };
                                                crate::widgets::syntax::code(
                                                    shown,
                                                    gpui::combine_highlights(
                                                        crate::widgets::syntax::highlights(shown),
                                                        mark,
                                                    ),
                                                )
                                            }),
                                    )
                            }))
                    })
                    .when(b.cut, |d| {
                        d.child(
                            div()
                                .px(px(12.))
                                .pb(px(8.))
                                .text_color(dim())
                                .child(format!(
                                    "\u{2026} only the start is shown (first {} KB / {} lines)",
                                    PREVIEW_BYTES / 1024,
                                    PREVIEW_LINES
                                )),
                        )
                    })
            }
        }
    }
}

/// The red mark of removed lines in the gutter of the file viewer (the caller sets `top` or `bottom`).
fn removed_line() -> Div {
    div()
        .absolute()
        .right(px(2.))
        .w(px(8.))
        .h(px(2.))
        .bg(hsla(t::ERROR))
}

/// A file the preview can show formatted.
pub fn is_markdown(path: &str) -> bool {
    let ext = Path::new(path).extension().and_then(|e| e.to_str());
    ext.is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

fn human_size(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.)
    } else {
        format!("{n} B")
    }
}

#[cfg(test)]
mod tests {
    use super::super::explorer_tree::Tree;
    use super::*;

    #[test]
    fn a_scan_of_the_session_left_is_dropped_and_one_of_this_session_lands() {
        // a scan as it comes back: compared with what the tree held when it began
        let git = |note: &str, held: &Tree| {
            let git = tree::GitListing {
                notes: vec![note.into()],
                ..Default::default()
            };
            Scanned::new(git, held.git.as_ref())
        };
        let mut t = Tree::default();
        // session A starts a scan, the person switches to B before it ends
        let a = t.begin();
        t.reset();
        assert!(t.git.is_none() && !t.loading);
        let b = t.begin();
        assert_ne!(a, b);
        // A's result lands late: nothing changes, B is still loading
        let late = git("a", &t);
        assert_eq!(t.land(a, "/b", late, "/b".into(), 0, true), None);
        assert!(t.git.is_none() && t.loading);
        // B's own result is kept
        let first = git("b", &t);
        assert_eq!(t.land(b, "/b", first, "/b".into(), 0, true), Some(true));
        assert!(t.git.as_ref().is_some_and(|g| g.notes == ["b"]) && !t.loading);
        assert_eq!(t.for_cwd, "/b");
        // the same answer again is no change
        let b2 = t.begin();
        let again = git("b", &t);
        assert_eq!(t.land(b2, "/b", again, "/b".into(), 1, true), Some(false));
        // compared with an answer another scan has replaced meanwhile: taken as a change
        let stale = git("b", &Tree::default());
        let b3 = t.begin();
        assert_eq!(t.land(b3, "/b", stale, "/b".into(), 1, true), Some(true));
        // the same session with another folder (a result for a folder no longer shown) is dropped too
        let c = t.begin();
        let other = git("c", &t);
        assert_eq!(t.land(c, "/c", other, "/b".into(), 0, true), None);
        assert!(!t.loading);
        // back to A: a fresh scan, B's tree is gone
        t.reset();
        assert!(t.git.is_none() && t.for_cwd.is_empty());
        let a2 = t.begin();
        let back = git("a", &t);
        assert!(t.land(a2, "/a", back, "/a".into(), 0, true).is_some());
        assert_eq!(t.for_cwd, "/a");
    }

    #[test]
    fn every_tab_says_to_open_a_previewed_session() {
        for tab in [
            ChatTab::Diff,
            ChatTab::Terminal,
            ChatTab::Browser,
            ChatTab::Files,
        ] {
            assert!(preview_note(tab).starts_with("Open this session"));
        }
    }

    #[test]
    fn the_preview_refuses_what_it_must_and_caps_what_it_shows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join(".env"), "KEY=1\n").unwrap();
        std::fs::write(root.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        std::fs::write(root.join("big.txt"), "x\n".repeat(PREVIEW_LINES + 10)).unwrap();
        let ok = read_preview(root, root, "a.txt", &Default::default()).unwrap();
        assert_eq!((ok.lines.len(), ok.cut), (2, false));
        assert!(
            read_preview(root, root, ".env", &Default::default())
                .unwrap_err()
                .contains("secret")
        );
        assert!(
            read_preview(root, root, "bin.dat", &Default::default())
                .unwrap_err()
                .contains("binary")
        );
        assert!(read_preview(root, root, "../a.txt", &Default::default()).is_err());
        assert!(read_preview(root, root, "/etc/hosts", &Default::default()).is_err());
        let big = read_preview(root, root, "big.txt", &Default::default()).unwrap();
        assert_eq!((big.lines.len(), big.cut), (PREVIEW_LINES, true));
        #[cfg(unix)]
        {
            let out = tempfile::tempdir().unwrap();
            std::fs::write(out.path().join("o.txt"), "outside").unwrap();
            std::os::unix::fs::symlink(out.path().join("o.txt"), root.join("link.txt")).unwrap();
            assert!(
                read_preview(root, root, "link.txt", &Default::default())
                    .unwrap_err()
                    .contains("outside")
            );
        }
    }
}
