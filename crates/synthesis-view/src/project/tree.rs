//! The file explorer's tree. A directory is read only when it is opened, whole (every entry, no cap), through a
//! handle with no link followed, and sorted once; the window draws only the rows on screen from [`Visible`],
//! which is made of ranges into the cached listings, so its cost follows the number of OPEN directories, not of
//! entries. Git is asked once per scan ([`git_listing`]) and mapped by path; ignored entries are listed and
//! marked, except secret-shaped and denied ones, which stay hidden. [`search`] finds names across the folder.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use synthesis_cli_ui_base::imgclip::RealExec;
use synthesis_config::Env;
use synthesis_core::secret_policy::SecretPolicy;

use super::{Git, clean_line, filediff, parse_status};

/// What a listing needs to know besides the disk: `git status` (letters, ignored paths) when the folder is a
/// repository in a trusted folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub git: bool,
    pub status: HashMap<String, char>,
    pub ignored: HashSet<String>,
}

/// One look at the repository for the whole tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitListing {
    pub listing: Listing,
    /// Why nothing is shown at all (the repository's programs cannot be switched off).
    pub refused: Option<String>,
    /// Lines shown above the tree (git was not run, or badges are missing).
    pub notes: Vec<String>,
}

/// The one `git status` of a scan: bounded, but far above the other calls' bound, so that a large change set
/// still gets its badges.
const STATUS_BYTES: usize = 64 << 20;
const STATUS_TIME: Duration = Duration::from_secs(20);
/// Directories opened by themselves on the first look (the parents of changed files); the rest open by hand.
const MAX_AUTO_OPEN: usize = 100;
/// Entries of a directory read before the first partial listing is handed out; then at every doubling.
const FIRST_CHUNK: usize = 2000;

/// `trusted` runs the hardened git for the status letters and the ignored paths; otherwise nothing but the disk
/// is read (a folder that is not trusted can name programs in its `.git/config`).
pub fn git_listing(cwd: &Path, env: &Env, trusted: bool) -> GitListing {
    let mut out = GitListing::default();
    if !trusted {
        return out;
    }
    let mut git = Git::new(env);
    // a `.git` that leads out of the folder is not a repository to run git in
    match filediff::gitdir_ok(cwd).and_then(|()| filediff::repo_ok(&git, cwd)) {
        Ok(true) => {}
        Ok(false) => return out,
        Err(why) => {
            out.notes.push(why);
            return out;
        }
    }
    let guards = match git.filter_guards(cwd) {
        Ok(g) => g,
        Err(why) => {
            out.refused = Some(format!("{why}; git was not run"));
            return out;
        }
    };
    // status paths are relative to the repository's top folder, which may be above this one
    let Some(prefix) = git
        .run(cwd, &["rev-parse", "--show-prefix"], b'\n')
        .map(|(o, _)| clean_line(String::from_utf8_lossy(&o).trim_end_matches(['\r', '\n'])))
    else {
        out.notes
            .push("git did not say where this folder is: no badges".to_string());
        return out;
    };
    git.exec = RealExec {
        timeout: STATUS_TIME,
        max: STATUS_BYTES,
    };
    let args = [
        "status",
        "--porcelain=v1",
        "-z",
        "--ignored",
        // not left to the repository's config: the ignored paths decide which secret names stay hidden
        "--untracked-files=normal",
        "--ignore-submodules=all",
    ];
    let Some((st, cut)) = git.run_with(cwd, &guards, &args, 0) else {
        out.notes
            .push("git status did not answer: no badges".to_string());
        return out;
    };
    if cut {
        out.notes
            .push("git status is too large: some badges are missing".to_string());
    }
    out.listing.git = true;
    for (p, c) in parse_status(&st) {
        let p = p.trim_end_matches('/');
        // an ignored folder at or above this one: everything here is ignored ("")
        if c == '!' && prefix.starts_with(&format!("{p}/")) {
            out.listing.ignored.insert(String::new());
            continue;
        }
        let Some(p) = p.strip_prefix(&prefix).map(str::to_string) else {
            continue; // elsewhere in the repository
        };
        if c == '!' {
            out.listing.ignored.insert(p);
        } else {
            out.listing.status.insert(p, c);
        }
    }
    out
}

/// The parents of the changed paths, shallowest first (at most 100: they are opened by themselves).
pub fn changed_dirs(l: &Listing) -> Vec<String> {
    let all: HashSet<&str> = l
        .status
        .keys()
        .flat_map(|p| p.match_indices('/').map(|(i, _)| &p[..i]))
        .collect();
    let mut all: Vec<&str> = all.into_iter().collect();
    all.sort_by_key(|d| (d.matches('/').count(), *d));
    all.into_iter()
        .take(MAX_AUTO_OPEN)
        .map(String::from)
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub name: Box<str>,
    pub dir: bool,
    /// A symbolic link: shown, never entered and never followed.
    pub link: bool,
    /// Ignored by git (itself or a folder above it).
    pub ignored: bool,
    /// `git status --porcelain` letter: `M`, `A`, `D`, `R`, `?`, `U` (conflicted).
    pub status: Option<char>,
}

/// A directory as it was read, sorted: folders first, then by [`natural_cmp`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirList {
    pub entries: Vec<Entry>,
    /// Entries left out because their names are not printable text (they could not be opened again by the name
    /// shown).
    pub odd: usize,
    /// The directory's modification time before it was read.
    pub mtime: Option<SystemTime>,
    /// False for a partial listing handed out while the read goes on.
    pub complete: bool,
}

fn order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    b.dir
        .cmp(&a.dir)
        .then_with(|| natural_cmp(&a.name, &b.name))
}

impl DirList {
    /// Sorts the entries; for a listing that did not come from [`read_dir`] (the WSL engine's pages).
    pub fn sort(&mut self) {
        self.entries.sort_unstable_by(order);
    }

    /// The index of the entry `name` (a folder is looked for first).
    pub fn position(&self, name: &str) -> Option<usize> {
        [true, false].into_iter().find_map(|dir| {
            self.entries
                .binary_search_by(|e| dir.cmp(&e.dir).then_with(|| natural_cmp(&e.name, name)))
                .ok()
        })
    }
}

/// Case-insensitive order in which runs of digits compare by value (`f2` before `f10`). Allocates nothing.
/// Equal in that sense, the bytes decide, so the order is total.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn digits(s: &str) -> (&str, &str) {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        (s[..n].trim_start_matches('0'), &s[n..])
    }
    fn fold(c: char) -> char {
        if c.is_ascii() {
            c.to_ascii_lowercase()
        } else {
            c.to_lowercase().next().unwrap_or(c)
        }
    }
    let (mut x, mut y) = (a, b);
    loop {
        let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) else {
            return x.len().cmp(&y.len()).then_with(|| a.cmp(b));
        };
        let o = if c.is_ascii_digit() && d.is_ascii_digit() {
            let ((m, xr), (n, yr)) = (digits(x), digits(y));
            (x, y) = (xr, yr);
            m.len().cmp(&n.len()).then_with(|| m.cmp(n))
        } else {
            (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]);
            fold(c).cmp(&fold(d))
        };
        if o != Ordering::Equal {
            return o;
        }
    }
}

/// The directory `comps` of `root` and what is needed to look into it WITHOUT following a link, even one put
/// in place after a check (unix: a handle, then one `openat` with NOFOLLOW per component and the entries read
/// from the handle; elsewhere a path that was checked component by component).
#[cfg(unix)]
type Here = std::os::fd::OwnedFd;
#[cfg(not(unix))]
type Here = PathBuf;

#[cfg(unix)]
fn open_here(root: &Path, comps: &[&str]) -> Option<Here> {
    use rustix::fs::{Mode, OFlags, open, openat};
    // the folder itself may be a link (the person chose it); nothing below it may be one
    let mut cur = open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    for c in comps {
        cur = openat(
            &cur,
            *c,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?;
    }
    Some(cur)
}

#[cfg(not(unix))]
fn open_here(root: &Path, comps: &[&str]) -> Option<Here> {
    let mut here = root.to_path_buf();
    for c in comps {
        here.push(c);
        if !std::fs::symlink_metadata(&here).ok()?.is_dir() {
            return None;
        }
    }
    Some(here)
}

/// Calls `f(name, dir, link)` for every entry (`name` is `None` when it is not text) until it says stop. The
/// type comes with the entry: no `stat` per entry (except where the file system does not say).
#[cfg(unix)]
fn for_names(h: &Here, mut f: impl FnMut(Option<&str>, bool, bool) -> bool) -> Option<()> {
    use rustix::fs::{AtFlags, Dir, FileType, statat};
    for e in Dir::read_from(h).ok()? {
        let Ok(e) = e else { continue };
        let raw = e.file_name();
        if matches!(raw.to_bytes(), b"." | b"..") {
            continue;
        }
        let ft = match e.file_type() {
            FileType::Unknown => statat(h, raw, AtFlags::SYMLINK_NOFOLLOW)
                .map_or(FileType::Unknown, |st| FileType::from_raw_mode(st.st_mode)),
            t => t,
        };
        if !f(
            raw.to_str().ok(),
            ft == FileType::Directory,
            ft == FileType::Symlink,
        ) {
            break;
        }
    }
    Some(())
}

#[cfg(not(unix))]
fn for_names(h: &Here, mut f: impl FnMut(Option<&str>, bool, bool) -> bool) -> Option<()> {
    for e in std::fs::read_dir(h).ok()?.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if !f(e.file_name().to_str(), ft.is_dir(), ft.is_symlink()) {
            break;
        }
    }
    Some(())
}

fn comps_of(dir: &str) -> Option<Vec<&str>> {
    let comps: Vec<&str> = dir.split('/').filter(|c| !c.is_empty()).collect();
    (!comps
        .iter()
        .any(|c| matches!(*c, "." | "..") || c.eq_ignore_ascii_case(".git")))
    .then_some(comps)
}

impl Listing {
    /// Whether `path` or a folder above it is ignored ("" in the set: the whole folder is).
    pub fn is_ignored(&self, path: &str) -> bool {
        self.ignored.contains("")
            || self.ignored.contains(path)
            || path
                .match_indices('/')
                .any(|(i, _)| self.ignored.contains(&path[..i]))
    }
}

/// Which ignored entries are not listed at all: secret-shaped names and the user's deny patterns. An ignored
/// `.env` was never in the tree and stays out of it. The policy is asked about ABSOLUTE paths against the
/// WORKSPACE folder, which may be above the folder shown.
struct Hide<'a> {
    secrets: &'a SecretPolicy,
    root: &'a Path,
    workspace: &'a Path,
    real: PathBuf,
    real_workspace: PathBuf,
}

impl<'a> Hide<'a> {
    fn new(root: &'a Path, workspace: &'a Path, secrets: &'a SecretPolicy) -> Self {
        let real = |p: &Path| synthesis_core::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        Self {
            secrets,
            root,
            workspace,
            real: real(root),
            real_workspace: real(workspace),
        }
    }

    fn hidden(&self, rel: &str, link: bool) -> bool {
        let (given, real) = (self.root.join(rel), self.real.join(rel));
        if link {
            // where it points counts too (this one asks the disk)
            return self.secrets.is_secret_target_in(&given, self.workspace);
        }
        // no link on the way (the folder was opened that way), so these are the real path: no disk access
        synthesis_core::secrets::is_secret_shaped_in(&real, &self.real_workspace)
            || self.secrets.deny_list().matches(&given, self.workspace)
            || self
                .secrets
                .deny_list()
                .matches(&real, &self.real_workspace)
    }
}

/// The modification time of the directory `dir`: unchanged means no entry was added, removed or renamed.
pub fn dir_mtime(root: &Path, dir: &str) -> Option<SystemTime> {
    std::fs::metadata(root.join(dir)).ok()?.modified().ok()
}

/// Reads the directory `dir` (relative, `/`-separated, "" is `root`) NOW. `progress` gets sorted partial
/// listings of a large directory while it is read. `None`: cancelled, or not a directory of the project (a link
/// on the way is not entered, it could lead out of the folder or round in a loop). `workspace` is the folder the
/// user's deny patterns are written for (`root` or a folder above it).
#[allow(clippy::too_many_arguments)]
pub fn read_dir(
    root: &Path,
    workspace: &Path,
    dir: &str,
    listing: &Listing,
    secrets: &SecretPolicy,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DirList),
) -> Option<DirList> {
    let comps = comps_of(dir)?;
    let mtime = dir_mtime(root, dir);
    let here = open_here(root, &comps)?;
    let hide = Hide::new(root, workspace, secrets);
    let inherited = listing.is_ignored(dir);
    let mut path = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let base = path.len();
    let mut out = DirList {
        mtime,
        ..Default::default()
    };
    let mut next = FIRST_CHUNK;
    for_names(&here, |name, is_dir, link| {
        let Some(name) = name.filter(|n| clean_line(n) == *n) else {
            out.odd += 1;
            return true;
        };
        if name == ".git" {
            return true;
        }
        path.truncate(base);
        path.push_str(name);
        let ignored = inherited || listing.ignored.contains(&path);
        if ignored && hide.hidden(&path, link) {
            return true;
        }
        out.entries.push(Entry {
            name: name.into(),
            dir: is_dir,
            link,
            ignored,
            status: listing.status.get(&path).copied(),
        });
        if out.entries.len() >= next {
            next *= 2;
            out.sort();
            progress(out.clone());
        }
        !cancel.load(Ordering::Relaxed)
    })?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    // files git reports as deleted are not on the disk but are still part of the project
    path.truncate(base);
    let mut gone: Vec<&str> = listing
        .status
        .iter()
        .filter(|(_, c)| **c == 'D')
        .filter_map(|(p, _)| p.strip_prefix(&path))
        .filter(|n| !n.is_empty() && !n.contains('/'))
        .collect();
    if !gone.is_empty() {
        let on_disk: HashSet<&str> = out.entries.iter().map(|e| &*e.name).collect();
        gone.retain(|n| !on_disk.contains(n));
        out.entries.extend(gone.into_iter().map(|n| Entry {
            name: n.into(),
            status: Some('D'),
            ..Default::default()
        }));
    }
    out.sort();
    out.complete = true;
    Some(out)
}

/// What the tree knows of one directory.
#[derive(Clone, Debug, Default)]
pub struct DirState {
    pub list: Option<Arc<DirList>>,
    pub error: Option<String>,
}

/// The rows of the tree as the window shows them: ranges of the cached listings and lines of text, in order.
/// Building it costs the number of open directories (a binary search each), whatever their size.
#[derive(Debug, Default)]
pub struct Visible {
    segments: Vec<Segment>,
    len: usize,
}

#[derive(Debug)]
struct Segment {
    start: usize,
    depth: u16,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Entries {
        dir: Arc<str>,
        list: Arc<DirList>,
        from: usize,
        to: usize,
    },
    Note(String),
}

/// One row.
pub enum Row<'a> {
    Entry {
        depth: u16,
        dir: &'a str,
        entry: &'a Entry,
    },
    /// A line of text, not an entry: not selectable, not opened.
    Note { depth: u16, text: &'a str },
}

/// `dir/name` ("" is the project).
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

impl Visible {
    /// The tree under the project: `notes` first, then the entries, each directory of `open` followed by its own.
    pub fn new(dirs: &HashMap<String, DirState>, open: &HashSet<String>, notes: &[String]) -> Self {
        let mut v = Self::default();
        for n in notes {
            v.note(0, format!("\u{2026} {n}"));
        }
        // the open directories by their parent
        let mut kids: HashMap<&str, Vec<&str>> = HashMap::new();
        for d in open {
            let parent = d.rsplit_once('/').map_or("", |(p, _)| p);
            kids.entry(parent).or_default().push(d);
        }
        v.add("", 0, dirs, &kids);
        v
    }

    fn add(
        &mut self,
        dir: &str,
        depth: u16,
        dirs: &HashMap<String, DirState>,
        kids: &HashMap<&str, Vec<&str>>,
    ) {
        let state = dirs.get(dir);
        if let Some(why) = state.and_then(|s| s.error.as_ref()) {
            self.note(depth, format!("\u{2026} {why}"));
        }
        let Some(list) = state.and_then(|s| s.list.clone()) else {
            if state.is_none_or(|s| s.error.is_none()) {
                self.note(depth, "\u{2026} reading".into());
            }
            return;
        };
        // where the open sub-directories are among the entries
        let mut cuts: Vec<(usize, &str)> = kids
            .get(dir)
            .into_iter()
            .flatten()
            .filter_map(|path| {
                let name = path.rsplit('/').next().unwrap_or(path);
                let at = list.position(name)?;
                list.entries[at].dir.then_some((at, *path))
            })
            .collect();
        cuts.sort_unstable();
        let name: Arc<str> = dir.into();
        let mut from = 0;
        for (at, path) in cuts {
            self.range(&name, &list, depth, from, at + 1);
            self.add(path, depth + 1, dirs, kids);
            from = at + 1;
        }
        self.range(&name, &list, depth, from, list.entries.len());
        if !list.complete {
            let n = list.entries.len();
            self.note(depth, format!("\u{2026} reading, {n} entries so far"));
        }
        if list.odd > 0 {
            let n = list.odd;
            self.note(
                depth,
                format!("\u{2026} {n} not shown: names that are not printable text"),
            );
        }
        if dir.is_empty() && list.complete && list.entries.is_empty() && list.odd == 0 {
            self.note(depth, "No files to list yet: the folder is empty.".into());
        }
    }

    fn range(&mut self, dir: &Arc<str>, list: &Arc<DirList>, depth: u16, from: usize, to: usize) {
        if from < to {
            self.segments.push(Segment {
                start: self.len,
                depth,
                kind: Kind::Entries {
                    dir: dir.clone(),
                    list: list.clone(),
                    from,
                    to,
                },
            });
            self.len += to - from;
        }
    }

    fn note(&mut self, depth: u16, text: String) {
        self.segments.push(Segment {
            start: self.len,
            depth,
            kind: Kind::Note(text),
        });
        self.len += 1;
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn row(&self, i: usize) -> Option<Row<'_>> {
        if i >= self.len {
            return None;
        }
        let at = self.segments.partition_point(|s| s.start <= i) - 1;
        let s = &self.segments[at];
        Some(match &s.kind {
            Kind::Entries {
                dir, list, from, ..
            } => Row::Entry {
                depth: s.depth,
                dir,
                entry: &list.entries[from + (i - s.start)],
            },
            Kind::Note(text) => Row::Note {
                depth: s.depth,
                text,
            },
        })
    }

    /// The path of the entry at row `i` (`None`: a line of text).
    pub fn path(&self, i: usize) -> Option<String> {
        match self.row(i)? {
            Row::Entry { dir, entry, .. } => Some(join(dir, &entry.name)),
            Row::Note { .. } => None,
        }
    }

    /// The row of the entry `path`, if it is shown.
    pub fn index_of(&self, path: &str) -> Option<usize> {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut found = None;
        self.segments.iter().find_map(|s| match &s.kind {
            Kind::Entries {
                dir,
                list,
                from,
                to,
            } if &**dir == parent => {
                let at = *found.get_or_insert_with(|| list.position(name));
                at.filter(|a| (*from..*to).contains(a))
                    .map(|a| s.start + a - from)
            }
            _ => None,
        })
    }
}

/// A name found by [`search`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub dir: bool,
    pub ignored: bool,
}

/// Matches kept; past it the walk stops and says so (type more to narrow).
pub const MAX_HITS: usize = 10_000;

/// How a [`search`] ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchEnd {
    pub scanned: usize,
    /// It stopped at [`MAX_HITS`].
    pub capped: bool,
    /// Folders that could not be read and names that are not text.
    pub unread: usize,
}

/// Finds the entries of the whole folder whose name contains `query` (any case; a query with `/` is matched
/// against the path), nearest the top first. Reads as [`read_dir`] does (no link followed, the same entries
/// hidden); only version-control directories are skipped. `report` gets the matches in batches with the number
/// of entries looked at. Memory holds the directories still to visit and one batch.
#[allow(clippy::too_many_arguments)]
pub fn search(
    root: &Path,
    workspace: &Path,
    query: &str,
    listing: &Listing,
    secrets: &SecretPolicy,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(Vec<Hit>, usize),
) -> SearchEnd {
    let needle = query.to_lowercase();
    let by_path = needle.contains('/');
    let hide = Hide::new(root, workspace, secrets);
    let mut end = SearchEnd::default();
    let mut queue = VecDeque::from([(String::new(), listing.is_ignored(""))]);
    let (mut batch, mut found, mut last) = (vec![], 0, Instant::now());
    let mut folded = String::new();
    while let Some((dir, inherited)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) || end.capped {
            break;
        }
        let Some(here) = comps_of(&dir).and_then(|c| open_here(root, &c)) else {
            end.unread += 1;
            continue;
        };
        let (mut hits, mut subs): (Vec<Hit>, Vec<(String, bool)>) = (vec![], vec![]);
        let read = for_names(&here, |name, is_dir, link| {
            end.scanned += 1;
            let Some(name) = name.filter(|n| clean_line(n) == *n) else {
                end.unread += 1;
                return true;
            };
            if is_dir && matches!(name, ".git" | ".hg" | ".svn") || name == ".git" {
                return true;
            }
            let path = join(&dir, name);
            let ignored = inherited || listing.ignored.contains(&path);
            if ignored && hide.hidden(&path, link) {
                return true;
            }
            folded.clear();
            let of = if by_path { path.as_str() } else { name };
            folded.extend(of.chars().flat_map(char::to_lowercase));
            if folded.contains(&needle) {
                hits.push(Hit {
                    path: path.clone(),
                    dir: is_dir,
                    ignored,
                });
            }
            if is_dir {
                subs.push((path, ignored));
            }
            // one directory can hold more matches than are kept
            hits.len() <= MAX_HITS && !cancel.load(Ordering::Relaxed)
        });
        if read.is_none() {
            end.unread += 1;
        }
        hits.sort_unstable_by(|a, b| natural_cmp(&a.path, &b.path));
        subs.sort_unstable_by(|a, b| natural_cmp(&a.0, &b.0));
        queue.extend(subs);
        end.capped = found + hits.len() > MAX_HITS;
        hits.truncate(MAX_HITS - found);
        found += hits.len();
        batch.append(&mut hits);
        if last.elapsed() >= Duration::from_millis(100) {
            report(std::mem::take(&mut batch), end.scanned);
            last = Instant::now();
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        report(batch, end.scanned);
    }
    end
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
