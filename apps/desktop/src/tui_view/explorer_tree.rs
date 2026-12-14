//! The state and the lists of the file explorer: which directories are read (off the UI thread, cancellable, a
//! large one shown while it is read), the virtualized tree rows, and the search by name across the folder. The
//! reading itself is `synthesis_view::project::tree`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, Focusable as _, InteractiveElement as _,
    IntoElement as _, Keystroke, ParentElement as _, ScrollStrategy, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::*, px,
    uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use synthesis_cli_ui_render::theme as t;
use synthesis_core::secret_policy::SecretPolicy;
use synthesis_view::project::tree::{
    self, DirList, DirState, GitListing, Hit, Row, SearchEnd, Visible,
};

use super::TuiView;
use super::panels::{dim, icon, strong, text, with_alpha};
use crate::theme::hsla;

/// Height of a row of the tree and of the search results.
const ROW: f32 = 21.;

/// Stops a background read or walk when it is dropped.
#[derive(Default)]
pub struct Cancel(pub Arc<AtomicBool>);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The tree of the session's folder.
#[derive(Default)]
pub struct Tree {
    /// What git said at the last scan (`None`: not scanned yet).
    pub git: Option<Arc<GitListing>>,
    /// The directories read, by path ("" is the folder).
    pub dirs: HashMap<String, DirState>,
    /// The letter each folder shows for the changes inside it.
    pub marks: HashMap<String, char>,
    /// The reads under way.
    pub reads: HashMap<String, Cancel>,
    /// The search by name, while it is open.
    pub find: Option<Find>,
    /// The next scan reads the open directories again whatever their modification time says (Refresh).
    pub force: bool,
    pub for_cwd: String,
    pub loading: bool,
    /// Changed files at the time of the scan: a different count means the tree is stale.
    pub at_changes: usize,
    /// Whether the folder was trusted at the scan (git) or not.
    pub trusted: bool,
    /// Bumped when the session shown changes: a scan or preview read that began under an older one is dropped.
    pub epoch: u64,
}

/// A scan's answer with everything that takes time worked out, off the UI thread.
pub struct Scanned {
    pub git: Arc<GitListing>,
    /// The folders the first look opens.
    pub auto_open: Vec<String>,
    marks: HashMap<String, char>,
    /// What it was compared with, and whether it says something else.
    before: Option<Arc<GitListing>>,
    changed: bool,
}

impl Scanned {
    pub fn new(git: GitListing, before: Option<&Arc<GitListing>>) -> Self {
        Self {
            auto_open: tree::changed_dirs(&git.listing),
            marks: super::explorer_git::folder_marks(&git.listing),
            changed: before.is_none_or(|b| **b != git),
            before: before.cloned(),
            git: Arc::new(git),
        }
    }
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
    /// one shown (`now_cwd`); `None` means it was dropped (a result of an older session changes nothing; one of
    /// another folder only ends `loading`). `Some(changed)`: git says something else than before.
    pub fn land(
        &mut self,
        epoch: u64,
        now_cwd: &str,
        scanned: Scanned,
        cwd: String,
        changes: usize,
        trusted: bool,
    ) -> Option<bool> {
        if epoch != self.epoch {
            return None;
        }
        // the folder changed under the same session: not kept, and `loading` must not stay set or the tab
        // reads "reading..." for ever (the next tick scans the folder now shown)
        self.loading = false;
        if cwd != now_cwd {
            return None;
        }
        // another scan landed since this one was compared: taken as a change
        let same = |a: &Option<Arc<GitListing>>, b: &Option<Arc<GitListing>>| match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let changed = scanned.changed || !same(&self.git, &scanned.before);
        if changed {
            self.marks = scanned.marks;
            self.git = Some(scanned.git);
        }
        (self.for_cwd, self.at_changes, self.trusted) = (cwd, changes, trusted);
        Some(changed)
    }

    /// The entry `path`, if its directory is read.
    pub fn entry(&self, path: &str) -> Option<&tree::Entry> {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let list = self.dirs.get(parent)?.list.as_ref()?;
        list.position(name).map(|i| &list.entries[i])
    }

    pub fn visible(&self, open: &HashSet<String>) -> Visible {
        let notes = self.git.as_ref().map_or(&[][..], |g| &g.notes[..]);
        Visible::new(&self.dirs, open, notes)
    }
}

/// The search by name.
pub struct Find {
    pub input: Entity<InputState>,
    _sub: Subscription,
    pub query: String,
    pub hits: Vec<Hit>,
    pub scanned: usize,
    /// `None` while the walk goes on.
    pub done: Option<SearchEnd>,
    pub sel: usize,
    /// WSL mode: the walk would have to run in the engine, which has no call for it.
    remote: bool,
    cancel: Cancel,
}

impl Find {
    /// What the line under the box says.
    fn status(&self) -> String {
        if self.remote {
            return "Search by name is not available in WSL mode yet.".into();
        }
        if self.query.is_empty() {
            return "Type part of a file name (a / searches paths).".into();
        }
        let n = self.hits.len();
        match self.done {
            None => format!("{n} found \u{b7} still scanning ({} entries)", self.scanned),
            Some(e) if e.capped => {
                format!("first {n} matches \u{b7} type more to narrow")
            }
            Some(e) if e.unread > 0 => format!(
                "{n} found in {} entries \u{b7} {} could not be read",
                e.scanned, e.unread
            ),
            Some(e) => format!("{n} found in {} entries", e.scanned),
        }
    }
}

enum ReadMsg {
    Part(DirList),
    /// The cached listing is still current.
    Same,
    Done(Result<DirList, String>),
}

enum FindMsg {
    Batch(Vec<Hit>, usize),
    Done(SearchEnd),
}

impl TuiView {
    /// The session's secret policy and the workspace folder its patterns are written for (the session folder
    /// or one above it; the session folder itself without a local session).
    pub(super) fn secrets(&self) -> (SecretPolicy, PathBuf) {
        let engine = self.live.as_ref().and_then(|l| l.live.engine.as_ref());
        let cwd = || Path::new(self.live.as_ref().map_or("", |l| l.live.cwd.as_str())).into();
        (
            engine.map(|e| e.secrets()).unwrap_or_default(),
            engine.and_then(|e| e.workspace_root()).unwrap_or_else(cwd),
        )
    }

    /// Whether git ignores the file `path` shown, or nobody can say yet (no scan landed).
    pub(super) fn maybe_ignored(&self, path: &str) -> bool {
        self.tree.entry(path).is_some_and(|e| e.ignored)
            || self
                .tree
                .git
                .as_ref()
                .is_none_or(|g| g.listing.is_ignored(path))
    }

    /// Reads the directory `dir` off the UI thread. Without `force` a cached listing whose directory has not
    /// changed since (modification time) is kept.
    pub(super) fn load_dir(&mut self, dir: String, force: bool, cx: &mut Context<Self>) {
        let (Some(lu), Some(git)) = (&self.live, self.tree.git.clone()) else {
            return;
        };
        if !force && self.tree.reads.contains_key(&dir) {
            return;
        }
        let (root, epoch) = (PathBuf::from(&lu.live.cwd), self.tree.epoch);
        let remote = lu.live.engine.clone().filter(|e| e.is_remote());
        let (secrets, workspace) = self.secrets();
        let cached = self
            .tree
            .dirs
            .get(&dir)
            .and_then(|s| s.list.as_ref())
            .filter(|l| l.complete && !force)
            .map(|l| l.mtime);
        let shown = self
            .tree
            .dirs
            .get(&dir)
            .and_then(|s| s.list.as_ref())
            .is_some_and(|l| l.complete);
        let cancel = Cancel::default();
        let flag = cancel.0.clone();
        // an older read of the same directory is cancelled as it is replaced
        self.tree.reads.insert(dir.clone(), cancel);
        let (tx, mut rx) = unbounded();
        let (name, stop) = (dir.clone(), flag.clone());
        cx.background_spawn(async move {
            let mut part = |l: DirList| {
                // a complete listing stays on screen until its replacement is whole
                if !shown {
                    tx.unbounded_send(ReadMsg::Part(l)).ok();
                }
            };
            let msg = match remote {
                Some(e) => ReadMsg::Done(
                    e.remote()
                        .ok_or_else(|| "not a WSL engine".to_string())
                        .and_then(|r| r.fs_list_dir(&name, &stop, &mut part)),
                ),
                None if cached
                    .is_some_and(|m| m.is_some() && m == tree::dir_mtime(&root, &name)) =>
                {
                    ReadMsg::Same
                }
                None => ReadMsg::Done(
                    tree::read_dir(
                        &root,
                        &workspace,
                        &name,
                        &git.listing,
                        &secrets,
                        &stop,
                        &mut part,
                    )
                    .ok_or_else(|| "it is not a folder of the project any more".to_string()),
                ),
            };
            tx.unbounded_send(msg).ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let kept = this.update(cx, |t, cx| {
                    // cancelled, replaced, or another session's
                    let current = t.tree.epoch == epoch
                        && t.tree
                            .reads
                            .get(&dir)
                            .is_some_and(|c| Arc::ptr_eq(&c.0, &flag));
                    if !current {
                        return false;
                    }
                    let state = t.tree.dirs.entry(dir.clone()).or_default();
                    match msg {
                        ReadMsg::Part(l) => state.list = Some(Arc::new(l)),
                        ReadMsg::Same => drop(t.tree.reads.remove(&dir)),
                        ReadMsg::Done(r) => {
                            *state = match r {
                                Ok(l) => DirState {
                                    list: Some(Arc::new(l)),
                                    error: None,
                                },
                                Err(why) => DirState {
                                    list: None,
                                    error: Some(format!(
                                        "could not read this folder: {}",
                                        synthesis_harness::sanitize_for_display(&why)
                                    )),
                                },
                            };
                            t.tree.reads.remove(&dir);
                        }
                    }
                    cx.notify();
                    true
                });
                if !kept.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Opens or closes a folder of the tree. Closing cancels what is being read under it.
    pub(super) fn toggle_dir(&mut self, path: &str, cx: &mut Context<Self>) {
        let below = format!("{path}/");
        let under = |d: &str| d == path || d.starts_with(&below);
        if self.ts.tree_open.remove(path) {
            self.tree.reads.retain(|d, _| !under(d));
            // half a listing is not kept: opening again reads it
            self.tree
                .dirs
                .retain(|d, s| !under(d) || s.list.as_ref().is_some_and(|l| l.complete));
        } else {
            self.ts.tree_open.insert(path.to_string());
            let load: Vec<String> = self
                .ts
                .tree_open
                .iter()
                .filter(|d| under(d))
                .cloned()
                .collect();
            for d in load {
                self.load_dir(d, false, cx);
            }
        }
        cx.notify();
    }

    /// One row of the tree.
    fn tree_row(&self, vis: &Visible, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let base = |depth: u16| {
            div()
                .id(("tree-row", i))
                .debug_selector(move || format!("tree-row-{i}"))
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(ROW))
                .pl(px(f32::from(depth) * 16.))
                .rounded(px(3.))
                .font_family(crate::brand::CODE_FONT)
        };
        let (depth, dir, e) = match vis.row(i) {
            Some(Row::Entry { depth, dir, entry }) => (depth, dir, entry),
            Some(Row::Note { depth, text }) => {
                return base(depth)
                    .text_color(dim())
                    .child(div().w(px(10.)).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .child(synthesis_harness::sanitize_for_display(text)),
                    )
                    .into_any_element();
            }
            None => return base(0).into_any_element(),
        };
        let path = tree::join(dir, &e.name);
        let sel = self.ts.tree_sel.as_deref() == Some(path.as_str());
        let open = e.dir && self.ts.tree_open.contains(&path);
        let mark = e.status.map(|c| (c.to_string(), c)).or_else(|| {
            let c = *self.tree.marks.get(&path).filter(|_| e.dir)?;
            Some(("\u{25CF}".into(), c))
        });
        let (is_dir, click) = (e.dir, path);
        row_look(base(depth), sel)
            .on_click(cx.listener(move |this, _, _, cx| {
                if is_dir {
                    this.toggle_dir(&click, cx);
                } else {
                    this.open_preview(click.clone(), cx);
                }
            }))
            .child(
                div()
                    .w(px(10.))
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(dim())
                    .child(if !e.dir {
                        ""
                    } else if open {
                        "\u{25BE}"
                    } else {
                        "\u{25B8}"
                    }),
            )
            .child(entry_icon(e.dir))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_color(if e.ignored {
                        dim()
                    } else if e.dir {
                        hsla(t::INFO)
                    } else if sel {
                        strong()
                    } else {
                        text()
                    })
                    .child(synthesis_harness::sanitize_for_display(&e.name)),
            )
            .children(e.link.then(|| {
                div()
                    .flex_none()
                    .pr(px(6.))
                    .text_size(px(10.))
                    .text_color(dim())
                    .child("link")
            }))
            .children(mark.map(|(l, c)| {
                div()
                    .pr(px(6.))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hsla(super::explorer_git::badge_colour(c)))
                    .child(l)
            }))
            .into_any_element()
    }

    /// The Files section's list: the tree, or the search while it is open. Only the rows on screen are built.
    pub(super) fn tree_column(&self, cx: &mut Context<Self>) -> Div {
        let column = div().flex_1().min_h(px(0.)).flex().flex_col();
        if let Some(f) = &self.tree.find {
            let list = uniform_list(
                "fx-found",
                f.hits.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|i| this.hit_row(i, cx)).collect()
                }),
            )
            .track_scroll(&self.ts.find_scroll)
            .flex_1()
            .px(px(8.));
            return column
                .child(
                    div()
                        .debug_selector(|| "fx-find".to_string())
                        .mx(px(8.))
                        .mt(px(6.))
                        .px(px(6.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(hsla(t::BORDER))
                        // the pane under it must not take the focus from the box
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(Input::new(&f.input).appearance(false).bordered(false)),
                )
                .child(
                    div()
                        .px(px(10.))
                        .py(px(4.))
                        .text_size(px(11.))
                        .text_color(dim())
                        .child(f.status()),
                )
                .child(list);
        }
        let vis = self.tree.visible(&self.ts.tree_open);
        let list = uniform_list(
            "fx-tree",
            vis.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.map(|i| this.tree_row(&vis, i, cx)).collect()
            }),
        )
        .track_scroll(&self.ts.tree_scroll)
        .flex_1()
        .px(px(8.))
        .py(px(4.));
        column.child(list)
    }

    fn hit_row(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some((f, h)) = self
            .tree
            .find
            .as_ref()
            .and_then(|f| f.hits.get(i).map(|h| (f, h)))
        else {
            return div().h(px(ROW)).into_any_element();
        };
        let (parent, name) = h.path.rsplit_once('/').unwrap_or(("", &h.path));
        let sel = f.sel == i;
        row_look(
            div()
                .id(("find-row", i))
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(ROW))
                .rounded(px(3.))
                .font_family(crate::brand::CODE_FONT),
            sel,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.open_hit(i, cx)))
        .child(entry_icon(h.dir))
        .child(
            div()
                .flex_none()
                .max_w(px(160.))
                .truncate()
                .when(h.ignored, |d| d.text_color(dim()))
                .child(synthesis_harness::sanitize_for_display(name)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(11.))
                .text_color(dim())
                .child(synthesis_harness::sanitize_for_display(parent)),
        )
        .into_any_element()
    }

    /// The search button of the Files header: opens the search box, or closes it.
    pub(super) fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.find.is_some() {
            return self.close_find(window, cx);
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search file names"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                this.start_find(cx);
            }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self.ts.scm.files_shut = false;
        self.tree.find = Some(Find {
            input,
            _sub: sub,
            query: String::new(),
            hits: vec![],
            scanned: 0,
            done: None,
            sel: 0,
            remote: self
                .live
                .as_ref()
                .and_then(|l| l.live.engine.as_ref())
                .is_some_and(|e| e.is_remote()),
            cancel: Cancel::default(),
        });
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tree.find = None;
        if let Some(i) = self
            .ts
            .tree_sel
            .as_deref()
            .and_then(|p| self.tree.visible(&self.ts.tree_open).index_of(p))
        {
            self.ts
                .tree_scroll
                .scroll_to_item(i, ScrollStrategy::Center);
        }
        // the keys go back where they were: the pane in an embedded view, else the prompt
        if let Some(f) = self.files_focus.clone() {
            window.focus(&f, cx);
        } else if let Some(lu) = &self.live {
            lu.prompt.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// The box changed: the walk under way is cancelled and a new one starts.
    pub(super) fn start_find(&mut self, cx: &mut Context<Self>) {
        let (Some(lu), Some(git)) = (&self.live, self.tree.git.clone()) else {
            return;
        };
        let root = PathBuf::from(&lu.live.cwd);
        let ((secrets, workspace), epoch) = (self.secrets(), self.tree.epoch);
        let Some(f) = self.tree.find.as_mut() else {
            return;
        };
        let query = f.input.read(cx).value().trim().to_string();
        if f.remote || query == f.query {
            return;
        }
        f.cancel = Cancel::default();
        (f.query, f.hits, f.scanned, f.done, f.sel) = (query.clone(), vec![], 0, None, 0);
        cx.notify();
        if query.is_empty() {
            return;
        }
        let flag = f.cancel.0.clone();
        let (tx, mut rx) = unbounded();
        let stop = flag.clone();
        cx.background_spawn(async move {
            let end = tree::search(
                &root,
                &workspace,
                &query,
                &git.listing,
                &secrets,
                &stop,
                &mut |hits, scanned| {
                    tx.unbounded_send(FindMsg::Batch(hits, scanned)).ok();
                },
            );
            tx.unbounded_send(FindMsg::Done(end)).ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let kept = this.update(cx, |t, cx| {
                    let same = t.tree.epoch == epoch;
                    let Some(f) = t
                        .tree
                        .find
                        .as_mut()
                        .filter(|f| same && Arc::ptr_eq(&f.cancel.0, &flag))
                    else {
                        return false;
                    };
                    match msg {
                        FindMsg::Batch(mut hits, scanned) => {
                            f.hits.append(&mut hits);
                            f.scanned = scanned;
                        }
                        FindMsg::Done(end) => f.done = Some(end),
                    }
                    cx.notify();
                    true
                });
                if !kept.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Puts `q` in the search box, as typing it does (the offscreen shots and the tests).
    #[cfg(any(test, feature = "shot"))]
    pub(super) fn type_find(&mut self, q: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &self.tree.find {
            let input = f.input.clone();
            input.update(cx, |s, cx| s.set_value(q.to_string(), window, cx));
            self.start_find(cx);
        }
    }

    /// Whether the walk of the search ended.
    #[cfg(any(test, feature = "shot"))]
    pub(super) fn find_done(&self) -> bool {
        self.tree.find.as_ref().is_some_and(|f| f.done.is_some())
    }

    /// A result: a file opens in the preview, a folder in the tree; the folders above it open in the tree.
    pub(super) fn open_hit(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(f) = self.tree.find.as_mut() else {
            return;
        };
        let Some(h) = f.hits.get(i).cloned() else {
            return;
        };
        f.sel = i;
        let above = h.path.match_indices('/').map(|(at, _)| &h.path[..at]);
        let all: Vec<&str> = above.chain(h.dir.then_some(h.path.as_str())).collect();
        for d in all {
            self.ts.tree_open.insert(d.to_string());
            self.load_dir(d.to_string(), false, cx);
        }
        if h.dir {
            // shown where it is
            self.tree.find = None;
            self.ts.tree_sel = Some(h.path);
            cx.notify();
        } else {
            self.open_preview(h.path, cx);
        }
    }

    /// Keys while the search box has the focus: Up/Down walk the results, Enter opens one, Esc closes the
    /// search; every other key is the box's. `None`: the box does not have the focus.
    pub(super) fn find_key(
        &mut self,
        ks: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        if self.pane_tab() != super::ChatTab::Files {
            return None;
        }
        let f = self.tree.find.as_mut()?;
        if !f.input.focus_handle(cx).is_focused(window) {
            return None;
        }
        if ks.modifiers.modified() {
            return Some(false);
        }
        match ks.key.as_str() {
            key @ ("up" | "down") => {
                let last = f.hits.len().saturating_sub(1);
                f.sel = if key == "down" {
                    (f.sel + 1).min(last)
                } else {
                    f.sel.saturating_sub(1)
                };
                self.ts
                    .find_scroll
                    .scroll_to_item(f.sel, ScrollStrategy::Nearest);
                cx.notify();
            }
            "enter" => {
                let i = f.sel;
                self.open_hit(i, cx);
            }
            "escape" => self.close_find(window, cx),
            _ => return Some(false),
        }
        Some(true)
    }
}

/// The colours of a selectable row.
fn row_look(row: Stateful<Div>, sel: bool) -> Stateful<Div> {
    row.cursor_pointer()
        .text_color(if sel { strong() } else { text() })
        .when(sel, |d| d.bg(hsla(t::ELEVATED)))
        .hover(|d| d.bg(with_alpha(hsla(t::TEXT_STRONG), 0.05)))
}

fn entry_icon(dir: bool) -> impl gpui::IntoElement {
    icon(
        if dir { "folder" } else { "file" },
        14.,
        if dir { hsla(t::INFO) } else { dim() },
    )
}
