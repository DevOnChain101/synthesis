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
use synthesis_view::project::{self, ProjectData};

use super::panels::{OnClick, dim, icon, strong, text, with_alpha};
use super::{ChatTab, TuiView, WantPane};
use crate::live::NoticeKind;
use crate::theme::hsla;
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
/// path that leaves the folder (`..`, an absolute path, a link out of it), a secret file, a file that is not
/// regular, binary content; reads at most [`PREVIEW_BYTES`] and shows at most [`PREVIEW_LINES`] lines.
pub fn read_preview(
    root: &Path,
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
    if secrets.is_secret_shaped_in(&real, &real_root) || secrets.is_secret_shaped_in(p, root) {
        return Err("a secret file (keys, .env, credentials) is not shown".into());
    }
    let meta = std::fs::metadata(&real).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let mut buf = Vec::new();
    std::fs::File::open(&real)
        .and_then(|f| f.take(PREVIEW_BYTES as u64 + 1).read_to_end(&mut buf))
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

/// The project tree of the session's folder.
#[derive(Default)]
pub struct Tree {
    pub data: Option<ProjectData>,
    pub for_cwd: String,
    pub loading: bool,
    /// Changed files at the time of the scan: a different count means the tree is stale.
    pub at_changes: usize,
    /// Whether the folder was trusted at the scan (git) or not (plain walk).
    pub trusted: bool,
    /// Bumped when the session shown changes: a scan or preview read that began under an older one is dropped.
    pub epoch: u64,
}

impl Tree {
    /// Another session's explorer: nothing of the old tree stays, and what is still being read for it is dropped.
    pub fn reset(&mut self) {
        *self = Tree {
            epoch: self.epoch + 1,
            ..Tree::default()
        };
    }

    /// A scan starts; the token it must present when it lands.
    pub fn begin(&mut self) -> u64 {
        self.loading = true;
        self.epoch
    }

    /// A scan of `cwd` landed: kept only when it began under the current session and its folder is still the
    /// one shown (`now_cwd`); false means it was dropped (a result of an older session changes nothing; one of another folder only ends `loading`).
    pub fn land(
        &mut self,
        epoch: u64,
        now_cwd: &str,
        d: ProjectData,
        cwd: String,
        changes: usize,
        trusted: bool,
    ) -> bool {
        if epoch != self.epoch {
            return false;
        }
        if cwd != now_cwd {
            // the folder changed under the same session: not kept, and `loading` must not stay set or the
            // tab reads "reading..." for ever (the next tick scans the folder now shown)
            self.loading = false;
            return false;
        }
        *self = Tree {
            data: Some(d),
            for_cwd: cwd,
            loading: false,
            at_changes: changes,
            trusted,
            epoch,
        };
        true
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

/// Paths of the tree rows (`dir/sub/file`), in row order.
pub fn row_paths(d: &ProjectData) -> Vec<String> {
    project::row_paths(d)
}

/// The rows to draw: a row under a closed directory is not built (the tree is "lazy": only what is open).
pub fn visible_rows(d: &ProjectData, open: &HashSet<String>) -> Vec<usize> {
    let paths = row_paths(d);
    let mut out = vec![];
    let mut hide_below: Option<u16> = None;
    for (i, r) in d.rows.iter().enumerate() {
        if let Some(depth) = hide_below {
            if r.depth > depth {
                continue;
            }
            hide_below = None;
        }
        out.push(i);
        if r.dir && !open.contains(&paths[i]) {
            hide_below = Some(r.depth);
        }
    }
    out
}

/// The directories to open at first: the parents of every changed path.
pub fn dirs_of_changes(d: &ProjectData) -> HashSet<String> {
    let paths = row_paths(d);
    let mut out = HashSet::new();
    for (i, r) in d.rows.iter().enumerate() {
        if r.status.is_some() {
            let mut p = Path::new(&paths[i]).parent();
            while let Some(q) = p.filter(|q| !q.as_os_str().is_empty()) {
                out.insert(q.to_string_lossy().into_owned());
                p = q.parent();
            }
        }
    }
    out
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
        if self.pane_tab() == ChatTab::Diff
            && !self.ts.diff_init
            && let Some(f) = lu.live.view.panes.files.last()
        {
            let p = f.path.clone();
            self.ts.diff_open.insert(p);
            self.ts.diff_init = true;
        }
        if self.pane_tab() == ChatTab::Terminal {
            self.term_tick(cx);
        }
        let Some(lu) = &self.live else { return };
        if self.pane_tab() == ChatTab::Terminal {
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
                self.pane_scroll.scroll_to_bottom();
            }
        }
        if self.pane_tab() == ChatTab::Files {
            // the plain listing of an untrusted folder gives way to the git one once it is trusted
            let stale = self.tree.for_cwd != lu.live.cwd
                || self.tree.at_changes != changes
                || self.tree.trusted != lu.live.trusted;
            if (self.tree.data.is_none() || stale) && !self.tree.loading {
                self.request_scan(cx);
            }
        }
    }

    /// The Browser tab shows the agent cursor and motion is on: the ring pulses and the cursor fades, so the
    /// window repaints every frame meanwhile.
    pub(super) fn pointer_animating(&self) -> bool {
        let Some(lu) = &self.live else { return false };
        self.pane_tab() == ChatTab::Browser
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
        let epoch = self.tree.begin();
        let (dir, env, trusted) = (PathBuf::from(&cwd), lu.cfg.env.clone(), lu.live.trusted);
        // Refresh lists the opened directories again; the first scan opens the parents of the changed files
        let open: Option<Vec<String>> = self
            .ts
            .tree_init
            .then(|| self.ts.tree_open.iter().cloned().collect());
        // WSL mode: the engine scans its own folder (a path of this machine would be the Windows view of it)
        let remote = lu.live.engine.clone().filter(|e| e.is_remote());
        let job = cx.background_spawn(async move {
            if let Some(e) = remote {
                return e
                    .remote()
                    .ok_or_else(|| "not a WSL engine".to_string())
                    .and_then(|r| {
                        let mut d = r.fs_list()?;
                        let all = open.unwrap_or_else(|| dirs_of_changes(&d).into_iter().collect());
                        d.load_open(&all, |dir| r.fs_list_dir(dir, 0).ok());
                        Ok(d)
                    })
                    .unwrap_or_else(|why| ProjectData {
                        loaded: true,
                        note: Some(why),
                        ..Default::default()
                    });
            }
            project::scan_lazy(&dir, &env, trusted, open.as_deref())
        });
        cx.spawn(async move |this, cx| {
            let d = job.await;
            this.update(cx, |t, cx| {
                let now = t
                    .live
                    .as_ref()
                    .map(|l| l.live.cwd.clone())
                    .unwrap_or_default();
                let open = (!t.ts.tree_init).then(|| dirs_of_changes(&d));
                if t.tree.land(epoch, &now, d, cwd, changes, trusted)
                    && let Some(open) = open
                {
                    t.ts.tree_open = open;
                    t.ts.tree_init = true;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads the entries of the directory `dir` off the UI thread, when it is opened or when its "... more" row is
    /// clicked (`append`: the next page, after the entries already listed).
    fn list_dir(&mut self, dir: String, append: bool, cx: &mut Context<Self>) {
        let (Some(lu), Some(d)) = (&self.live, &self.tree.data) else {
            return;
        };
        let skip = if append { d.loaded(&dir) } else { 0 };
        let (root, listing) = (PathBuf::from(&lu.live.cwd), d.listing.clone());
        let (cwd, epoch) = (lu.live.cwd.clone(), self.tree.epoch);
        let remote = lu.live.engine.clone().filter(|e| e.is_remote());
        let name = dir.clone();
        let job = cx.background_spawn(async move {
            let why = match remote {
                Some(e) => match e.remote().ok_or("not a WSL engine".to_string()) {
                    Ok(r) => match r.fs_list_dir(&name, skip) {
                        Ok(rows) => return rows,
                        Err(why) => why,
                    },
                    Err(why) => why,
                },
                None => match project::children_rows(&root, &name, &listing, skip) {
                    Some(rows) => return rows,
                    None => "it is not a folder of the project any more".to_string(),
                },
            };
            let depth = name.split('/').filter(|c| !c.is_empty()).count() as u16;
            vec![project::notice_row(
                depth,
                &format!(
                    "could not read this folder: {}",
                    synthesis_harness::sanitize_for_display(&why)
                ),
            )]
        });
        cx.spawn(async move |this, cx| {
            let rows = job.await;
            this.update(cx, |t, cx| {
                let same =
                    t.tree.epoch == epoch && t.live.as_ref().is_some_and(|l| l.live.cwd == cwd);
                if let (true, Some(d)) = (same, t.tree.data.as_mut()) {
                    d.put_children(&dir, rows, append);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// A click on a file of the tree: select it and read it off the UI thread.
    fn open_preview(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(lu) = &self.live else { return };
        let root = PathBuf::from(&lu.live.cwd);
        self.ts.tree_sel = Some(path.clone());
        self.ts.preview = None;
        (self.ts.sel, self.ts.menu) = (None, None);
        let (rel, for_diff) = (path.clone(), path.clone());
        let epoch = self.tree.epoch;
        let remote = lu.live.engine.clone().filter(|e| e.is_remote());
        let secrets = lu
            .live
            .engine
            .as_ref()
            .map(|e| e.secrets())
            .unwrap_or_default();
        let job = cx.background_spawn(async move {
            match remote {
                Some(e) => e
                    .remote()
                    .ok_or_else(|| "not a WSL engine".to_string())
                    .and_then(|r| r.fs_read(&rel))
                    .map(|(lines, size, cut)| PreviewText { lines, size, cut }),
                None => read_preview(&root, &rel, &secrets),
            }
        });
        cx.spawn(async move |this, cx| {
            let body = job.await;
            this.update(cx, |t, cx| {
                // a file read under another session's root is not this session's preview
                if t.tree.epoch == epoch && t.ts.tree_sel.as_deref() == Some(path.as_str()) {
                    t.ts.preview = Some(Preview { path, body });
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
        self.tree.data.as_ref().is_some_and(|d| {
            row_paths(d)
                .iter()
                .zip(&d.rows)
                .any(|(p, r)| p == path && !r.dir && r.more == 0 && !r.notice)
        })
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
        let Some(d) = &self.tree.data else {
            return false;
        };
        let paths = row_paths(d);
        let vis = visible_rows(d, &self.ts.tree_open);
        let at = vis
            .iter()
            .position(|i| self.ts.tree_sel.as_deref() == Some(paths[*i].as_str()));
        let next = match (at, down) {
            (None, _) => vis.first(),
            (Some(a), true) => vis.get(a + 1),
            (Some(a), false) => a.checked_sub(1).and_then(|a| vis.get(a)),
        };
        let Some(&i) = next else { return true };
        let path = paths[i].clone();
        if d.rows[i].dir || d.rows[i].more > 0 || d.rows[i].notice {
            self.ts.tree_sel = Some(path);
            cx.notify();
        } else {
            self.open_preview(path, cx);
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
        if self.pane_tab() != ChatTab::Files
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
        let Some(d) = &self.tree.data else { return };
        let Some(r) = row_paths(d)
            .iter()
            .position(|p| p == path)
            .map(|i| &d.rows[i])
        else {
            return;
        };
        let (dir, more, notice) = (r.dir, r.more > 0, r.notice);
        if notice || self.previewing() {
        } else if more {
            let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
            self.list_dir(parent.to_string(), true, cx);
        } else if dir {
            if !self.ts.tree_open.remove(path) {
                self.ts.tree_open.insert(path.to_string());
                self.list_dir(path.to_string(), false, cx);
            }
            cx.notify();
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
        self.tree.data.is_some() && !self.tree.loading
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

    /// The body of a tab other than chat.
    pub(super) fn pane(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let empty;
        let live = match &self.live {
            Some(l) => &l.live,
            None => {
                empty = crate::live::Live::new();
                &empty
            }
        };
        let tab = self.pane_tab();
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
        let body = if p.read(cx).agent {
            div()
                .id(("pane", self.ts.tab as usize))
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(&self.pane_scroll)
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
        let Some(d) = self.tree.data.as_ref() else {
            return shell(div().p(px(14.)).child(note(if self.tree.loading {
                "reading the project..."
            } else {
                "The project tree loads when this tab opens."
            })));
        };
        if let Some(n) = &d.note {
            return shell(
                div()
                    .child(self.fx_header())
                    .child(div().p(px(14.)).child(note(n.clone()))),
            );
        }
        let paths = row_paths(d);
        let vis = visible_rows(d, &self.ts.tree_open);
        let marks = super::explorer_git::folder_marks(d);
        let mut rows = div().flex().flex_col().py(px(4.)).px(px(8.));
        for i in vis {
            let r = &d.rows[i];
            let path = paths[i].clone();
            let sel = self.ts.tree_sel.as_deref() == Some(path.as_str());
            let open = self.ts.tree_open.contains(&path);
            let ignored = r.status == Some('!') || d.listing.ignored.contains(&path);
            let st = r
                .status
                .filter(|c| *c != '!')
                .or_else(|| marks.get(&path).copied().filter(|_| r.dir))
                .map(|c| {
                    let own = r.status == Some(c);
                    (
                        if own {
                            c.to_string()
                        } else {
                            "\u{25CF}".into()
                        },
                        hsla(super::explorer_git::badge_colour(c)),
                    )
                });
            let click_path = path.clone();
            let (dir, more, notice) = (r.dir, r.more > 0, r.notice);
            let tag = if r.link {
                Some("link")
            } else if r.generated {
                Some("generated")
            } else {
                None
            };
            rows = rows.child(
                div()
                    .id(("tree-row", i))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(21.))
                    .pl(px(f32::from(r.depth) * 16.))
                    .rounded(px(3.))
                    .cursor_pointer()
                    .text_color(if sel { strong() } else { text() })
                    .when(sel, |d| d.bg(hsla(t::ELEVATED)))
                    .hover(|d| d.bg(with_alpha(hsla(t::TEXT_STRONG), 0.05)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if notice {
                            // text only
                        } else if more {
                            // the page after the entries listed, in the directory this row ends
                            let parent = click_path.rsplit_once('/').map_or("", |(p, _)| p);
                            this.list_dir(parent.to_string(), true, cx);
                        } else if dir {
                            if !this.ts.tree_open.remove(&click_path) {
                                this.ts.tree_open.insert(click_path.clone());
                                this.list_dir(click_path.clone(), false, cx);
                            }
                            cx.notify();
                        } else {
                            this.open_preview(click_path.clone(), cx);
                        }
                    }))
                    .child(
                        div()
                            .w(px(10.))
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(dim())
                            .child(if !dir {
                                ""
                            } else if open {
                                "\u{25BE}"
                            } else {
                                "\u{25B8}"
                            }),
                    )
                    .when(!more && !notice, |d| {
                        d.child(icon(
                            if dir { "folder" } else { "file" },
                            14.,
                            if dir { hsla(t::INFO) } else { dim() },
                        ))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(if more || notice || ignored {
                                dim()
                            } else if dir {
                                hsla(t::INFO)
                            } else if sel {
                                strong()
                            } else {
                                text()
                            })
                            .child(synthesis_harness::sanitize_for_display(&r.name)),
                    )
                    .children(tag.map(|l| {
                        div()
                            .flex_none()
                            .pr(px(6.))
                            .text_size(px(10.))
                            .text_color(dim())
                            .child(l)
                    }))
                    .children(st.map(|(l, c)| {
                        div()
                            .pr(px(6.))
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(c)
                            .child(l)
                    })),
            );
        }
        if d.rows.is_empty() {
            rows = rows.child(note(
                "No files to list yet: the project has no tracked or new files.",
            ));
        }
        if d.truncated {
            rows = rows.child(
                div()
                    .px(px(6.))
                    .text_color(dim())
                    .child("\u{2026} cut at the display limit"),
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
            .child(self.section_header(
                "fx-files-head",
                self.files_title(),
                !self.ts.scm.files_shut,
                cx,
                |this, _, cx| this.toggle_files(cx),
            ))
            .when(!self.ts.scm.files_shut, |d| {
                d.child(
                    div()
                        .id("fx-tree")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .child(rows),
                )
            })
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
            this.ts.copied_at = Some(std::time::Instant::now());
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
                        .child(div().p(px(14.)).text_color(text()).child(
                            TextView::markdown(("fx-md", id), b.lines.join("\n")).selectable(true),
                        ));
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
    use super::*;
    use synthesis_view::project::TreeRow;

    fn row(depth: u16, name: &str, dir: bool, status: Option<char>) -> TreeRow {
        TreeRow {
            depth,
            name: name.into(),
            dir,
            status,
            ..Default::default()
        }
    }

    fn of(rows: Vec<TreeRow>) -> ProjectData {
        ProjectData {
            loaded: true,
            rows,
            ..Default::default()
        }
    }

    #[test]
    fn a_scan_of_a_folder_no_longer_shown_does_not_leave_the_tab_reading_for_ever() {
        let mut t = Tree::default();
        let e = t.begin();
        assert!(t.loading);
        assert!(!t.land(e, "/b", of(vec![]), "/a".into(), 0, true));
        assert!(
            !t.loading && t.data.is_none(),
            "dropped, and the next tick may scan again"
        );
    }

    #[test]
    fn a_scan_that_began_under_another_session_is_dropped() {
        let mut t = Tree::default();
        // session A starts a scan, the person switches to B before it ends
        let a = t.begin();
        t.reset();
        assert!(t.data.is_none() && !t.loading);
        let b = t.begin();
        assert_ne!(a, b);
        // A's result lands late: nothing changes, B is still loading
        assert!(!t.land(
            a,
            "/b",
            of(vec![row(0, "a.rs", false, None)]),
            "/b".into(),
            0,
            true
        ));
        assert!(t.data.is_none() && t.loading);
        // B's own result is kept
        assert!(t.land(
            b,
            "/b",
            of(vec![row(0, "b.rs", false, None)]),
            "/b".into(),
            0,
            true
        ));
        assert!(t.data.as_ref().is_some_and(|d| d.rows[0].name == "b.rs") && !t.loading);
        assert_eq!(t.for_cwd, "/b");
        // the same session with another folder (a result for a folder no longer shown) is dropped too
        let c = t.begin();
        assert!(!t.land(c, "/c", of(vec![]), "/b".into(), 0, true));
        // back to A: a fresh scan, B's tree is gone
        t.reset();
        assert!(t.data.is_none() && t.for_cwd.is_empty());
        let a2 = t.begin();
        assert!(t.land(
            a2,
            "/a",
            of(vec![row(0, "a.rs", false, None)]),
            "/a".into(),
            0,
            true
        ));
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

    fn data() -> ProjectData {
        ProjectData {
            loaded: true,
            rows: vec![
                row(0, "src", true, None),
                row(1, "lib", true, None),
                row(2, "a.rs", false, Some('M')),
                row(1, "main.rs", false, None),
                row(0, "tests", true, None),
                row(1, "t.rs", false, None),
                row(0, "README.md", false, None),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn row_paths_follow_the_depth() {
        let p = row_paths(&data());
        assert_eq!(
            p,
            [
                "src",
                "src/lib",
                "src/lib/a.rs",
                "src/main.rs",
                "tests",
                "tests/t.rs",
                "README.md"
            ]
        );
    }

    #[test]
    fn only_open_directories_show_their_rows() {
        let d = data();
        assert_eq!(visible_rows(&d, &HashSet::new()), [0, 4, 6]);
        let open: HashSet<String> = ["src".to_string()].into();
        assert_eq!(visible_rows(&d, &open), [0, 1, 3, 4, 6]);
        let open: HashSet<String> = ["src".to_string(), "src/lib".to_string()].into();
        assert_eq!(visible_rows(&d, &open), [0, 1, 2, 3, 4, 6]);
    }

    #[test]
    fn changed_files_open_their_directories() {
        let o = dirs_of_changes(&data());
        assert_eq!(o, ["src".to_string(), "src/lib".to_string()].into());
    }

    #[test]
    fn opening_directories_lists_them_and_a_huge_closed_one_costs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let w = dir.path();
        std::fs::create_dir_all(w.join("crates/x/src")).unwrap();
        std::fs::write(w.join("crates/x/src/lib.rs"), "x").unwrap();
        std::fs::create_dir_all(w.join("target/debug")).unwrap();
        std::fs::write(
            w.join("target/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        std::fs::create_dir_all(w.join("big")).unwrap();
        for i in 0..(project::DIR_ROWS + 5) {
            std::fs::write(w.join(format!("big/f{i:05}")), "").unwrap();
        }
        let env = synthesis_config::Env::from_pairs::<&str, &str>([]);
        let mut d = project::scan_lazy(w, &env, false, Some(&[]));
        let mut open: HashSet<String> = HashSet::new();
        let shown = |d: &ProjectData, open: &HashSet<String>| -> Vec<String> {
            let p = row_paths(d);
            visible_rows(d, open)
                .into_iter()
                .map(|i| p[i].clone())
                .collect()
        };
        assert_eq!(shown(&d, &open), ["big", "crates", "target"]);
        // a click opens a directory and lists it (what `list_dir` does off the thread)
        for dir in ["crates", "crates/x", "crates/x/src"] {
            open.insert(dir.into());
            let rows = project::children_rows(w, dir, &d.listing, 0).unwrap();
            d.put_children(dir, rows, false);
        }
        assert_eq!(
            shown(&d, &open),
            [
                "big",
                "crates",
                "crates/x",
                "crates/x/src",
                "crates/x/src/lib.rs",
                "target"
            ]
        );
        // `target` is a closed, labelled row; opening it lists it, nothing else changes
        assert!(d.rows.iter().any(|r| r.name == "target" && r.generated));
        // the cut directory ends in a "more" row whose parent is the directory to page
        open.insert("big".into());
        let rows = project::children_rows(w, "big", &d.listing, 0).unwrap();
        d.put_children("big", rows, false);
        let all = shown(&d, &open);
        let more = all.iter().find(|p| p.starts_with("big/\u{2026}")).unwrap();
        assert_eq!(more.rsplit_once('/').map(|(p, _)| p), Some("big"));
        assert_eq!(d.loaded("big"), project::DIR_ROWS);
    }

    #[test]
    fn the_preview_refuses_what_it_must_and_caps_what_it_shows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join(".env"), "KEY=1\n").unwrap();
        std::fs::write(root.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        std::fs::write(root.join("big.txt"), "x\n".repeat(PREVIEW_LINES + 10)).unwrap();
        let ok = read_preview(root, "a.txt", &Default::default()).unwrap();
        assert_eq!((ok.lines.len(), ok.cut), (2, false));
        assert!(
            read_preview(root, ".env", &Default::default())
                .unwrap_err()
                .contains("secret")
        );
        assert!(
            read_preview(root, "bin.dat", &Default::default())
                .unwrap_err()
                .contains("binary")
        );
        assert!(read_preview(root, "../a.txt", &Default::default()).is_err());
        assert!(read_preview(root, "/etc/hosts", &Default::default()).is_err());
        let big = read_preview(root, "big.txt", &Default::default()).unwrap();
        assert_eq!((big.lines.len(), big.cut), (PREVIEW_LINES, true));
        #[cfg(unix)]
        {
            let out = tempfile::tempdir().unwrap();
            std::fs::write(out.path().join("o.txt"), "outside").unwrap();
            std::os::unix::fs::symlink(out.path().join("o.txt"), root.join("link.txt")).unwrap();
            assert!(
                read_preview(root, "link.txt", &Default::default())
                    .unwrap_err()
                    .contains("outside")
            );
        }
    }
}
