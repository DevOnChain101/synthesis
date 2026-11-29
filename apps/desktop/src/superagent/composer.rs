//! What the two Super Agent composers share around the box: the place chips above it (scope, folder, git branch)
//! and the attach button in front of the model chip, with the rules of what may be attached.
//!
//! Attaching writes the same `@path` mention a person types (the engine expands it when the message is sent and
//! applies its rules again); an image goes the image way of the session. Nothing the mention rules refuse is
//! written: outside the working folders, a secret file, a read-deny rule.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, PathPromptOptions, StatefulInteractiveElement as _,
    Styled as _, Task, Window, div, px,
};
use synthesis_core::WorkspaceContext;
use synthesis_harness::sanitize_for_display;

use super::kit::text;
use super::tokens::{self as t, hsla};
use crate::widgets::chrome::icon;

// ------------------------------------------------------------------------------------------ the branch

/// A branch read is shown this long before the next draw reads it again (a checkout changes it).
const FRESH: Duration = Duration::from_secs(5);

/// The git branch of the composer's folder, read off the UI thread (`git_head`: no `git` process runs).
#[derive(Default)]
pub struct Place {
    folder: Option<PathBuf>,
    branch: Option<String>,
    read_at: Option<Instant>,
    task: Option<Task<()>>,
}

impl Place {
    pub fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    /// Called at each draw with the folder on screen (`None`: none, or one on another machine).
    pub fn follow(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        if folder != self.folder {
            // another folder: its branch is not this one's, and a read under way is dropped
            *self = Self {
                folder,
                ..Self::default()
            };
        }
        let Some(dir) = self.folder.clone() else {
            return;
        };
        if self.task.is_some() || self.read_at.is_some_and(|at| at.elapsed() < FRESH) {
            return;
        }
        let job = cx.background_spawn(async move { crate::git_head::branch_of(&dir) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let branch = job.await;
            this.update(cx, |p, cx| {
                p.task = None;
                p.read_at = Some(Instant::now());
                if p.branch != branch {
                    p.branch = branch;
                    cx.notify();
                }
            })
            .ok();
        }));
    }
}

/// A folder with a branch for the shots: only `.git/HEAD` is written, under the temp directory.
#[cfg(feature = "shot")]
pub(crate) fn shot_repo() -> PathBuf {
    let dir = std::env::temp_dir().join("synthesis-shot/payments-api");
    let _ = std::fs::create_dir_all(dir.join(".git"));
    let _ = std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/feature/refunds\n");
    dir
}

// ------------------------------------------------------------------------------------------ the chips

fn chip(id: &'static str, glyph: &'static str, label: String) -> gpui::Stateful<gpui::Div> {
    text(t::T2, t::W_MEDIUM, t::TEXT_STRONG)
        .id(id)
        .debug_selector(move || id.to_string())
        .flex()
        .items_center()
        .gap(px(t::S1))
        .min_w(px(0.))
        .h(px(24.))
        .px(px(t::S3))
        .rounded(px(t::R_PILL))
        .bg(t::hover())
        .child(icon(glyph, 12., hsla(t::TEXT)))
        .child(div().min_w(px(0.)).truncate().child(label))
}

/// Where the chat works (information only): the machine, the folder, its branch when it is a git work tree.
/// `path` is the whole folder, as given (empty: not known yet, no folder chip).
pub fn place_row(scope: String, path: &str, branch: Option<&str>) -> AnyElement {
    let name = Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    let full = sanitize_for_display(path);
    div()
        .flex()
        .gap(px(t::S2))
        .min_w(px(0.))
        .child(chip("sa-chat-scope", "monitor", scope))
        .children((!path.is_empty()).then(|| {
            chip("sa-chat-folder", "folder", sanitize_for_display(&name)).tooltip(
                move |_, cx| -> gpui::AnyView { cx.new(|_| crate::ui::Tip(full.clone())).into() },
            )
        }))
        // `branch_of` already cleaned and cut the name
        .children(branch.map(|b| chip("sa-chat-branch", "git-branch", b.to_string())))
        .into_any_element()
}

// ------------------------------------------------------------------------------------------ attaching

/// What the picker is asked for. Where one dialog cannot select both files and folders (Windows, Linux), there are
/// two buttons and `folders` says which one was pressed.
pub fn prompt_options(mixed: bool, folders: bool) -> PathPromptOptions {
    PathPromptOptions {
        files: mixed || !folders,
        directories: mixed || folders,
        multiple: true,
        prompt: Some("Attach".into()),
    }
}

pub type OnAttach = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// The attach button(s): tab stops, Enter, Space or a click open the native picker (`on(folders)`).
pub fn attach_buttons(
    focus: &[FocusHandle; 2],
    window: &Window,
    cx: &App,
    on: OnAttach,
) -> Vec<AnyElement> {
    let mixed = cx.can_select_mixed_files_and_dirs();
    let one = |id: &'static str, glyph: &'static str, tip: &'static str, folders: bool| {
        let handle = &focus[usize::from(folders)];
        let (a, b) = (on.clone(), on.clone());
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .track_focus(handle)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded(px(t::R_PILL))
            .border_1()
            .border_color(if handle.is_focused(window) {
                hsla(t::ACCENT)
            } else {
                t::alpha(t::TEXT_STRONG, 0.09)
            })
            .cursor_pointer()
            .hover(|d| d.bg(t::hover()))
            .tooltip(move |_, cx| -> gpui::AnyView {
                cx.new(|_| crate::ui::Tip(tip.into())).into()
            })
            .on_click(move |_, w, cx| a(folders, w, cx))
            .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                if !ev.is_held && matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    b(folders, w, cx)
                }
            })
            .child(icon(glyph, 12., hsla(t::TEXT)))
            .into_any_element()
    };
    if mixed {
        vec![one("sa-attach", "plus", "Attach a file or folder", false)]
    } else {
        vec![
            one("sa-attach", "plus", "Attach a file", false),
            one("sa-attach-folder", "folder", "Attach a folder", true),
        ]
    }
}

fn extension(p: &Path) -> String {
    p.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// The image kinds the sessions send.
pub fn is_image(p: &Path) -> bool {
    matches!(extension(p).as_str(), "png" | "jpg" | "jpeg")
}

/// The `@` mention of `p`, or why it may not be attached. The same rules the engine applies when it expands the
/// mention (`expand_mentions` and the session's read-deny rules), checked before anything is written.
pub fn mention(
    ws: &WorkspaceContext,
    denied: &dyn Fn(&Path) -> bool,
    p: &Path,
) -> Result<String, String> {
    let outside = || "outside the workspace: only files inside it can be attached".to_string();
    let real = ws.resolve(&p.to_string_lossy()).map_err(|_| outside())?;
    let real = synthesis_core::canonicalize(&real).map_err(|e| e.to_string())?;
    let kind = std::fs::metadata(&real).map_err(|e| e.to_string())?;
    if !(kind.is_file() || kind.is_dir()) {
        return Err("not a file or a folder".into());
    }
    let (sp, root) = (&ws.secrets, &ws.root);
    if [p, real.as_path()]
        .iter()
        .any(|p| sp.is_secret_path(p, root) || sp.is_secret_shaped_in(p, root))
    {
        return Err("a secret file is never attached".into());
    }
    if denied(&real) {
        return Err("blocked by a permission rule".into());
    }
    // `expand_mentions` leaves these to the image path, so a mention of one would add nothing
    if matches!(
        extension(&real).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp"
    ) {
        return Err("only PNG or JPEG images can be attached, as images in a session".into());
    }
    let cwd = synthesis_core::canonicalize(&ws.cwd).map_err(|e| e.to_string())?;
    let rel = real.strip_prefix(&cwd).unwrap_or(&real);
    let mut rel = rel.to_string_lossy().into_owned();
    if cfg!(windows) {
        rel = rel.replace('\\', "/");
    }
    if rel.is_empty() {
        rel = ".".into();
    }
    if kind.is_dir() && !rel.ends_with('/') {
        rel.push('/');
    }
    let spaced = rel.contains(char::is_whitespace);
    // a name that cannot be shown as it is, or that would end its own quotes, never goes into the message
    if rel.chars().any(char::is_control)
        || sanitize_for_display(&rel) != rel
        || (rel.contains('"') && (spaced || rel.starts_with('"')))
    {
        return Err("its name cannot be written as a mention".into());
    }
    Ok(if spaced {
        format!("@\"{rel}\"")
    } else {
        format!("@{rel}")
    })
}

/// [`mention`] for a chat whose engine has not started: the working folder, the secret rules and the read-deny
/// rules an engine of that folder would load (untrusted project: it can only add). The engine checks again.
pub fn mention_before_start(
    env: &synthesis_config::Env,
    folder: &Path,
    p: &Path,
) -> Result<String, String> {
    let h = synthesis_app::homes(env)?;
    let root = synthesis_app::run::workspace_root(folder, &h.user);
    let lc = synthesis_config::LoadContext {
        cwd: folder,
        synthesis_home: &h.synthesis,
        user_home: &h.user,
        env,
    };
    let settings =
        synthesis_settings::load_settings(&lc, synthesis_config::ProjectTrust::Untrusted);
    // an unreadable settings file would silently drop its deny rules
    if !settings.errors.is_empty() {
        return Err("a settings file cannot be read; fix it in Settings first".into());
    }
    let (secrets, _) =
        synthesis_app::ctx::secret_policy(&settings.synthesis.secrets_deny, &h.user, Some(&root));
    let ws = WorkspaceContext::open("attach", &root, folder, &[], root.join(".synt"), "attach")
        .map_err(|e| e.to_string())?
        .with_secrets(secrets);
    let perms = synthesis_permissions::Permissions::new(
        synthesis_permissions::PermissionRules {
            deny: settings.permissions.deny.clone(),
            ..Default::default()
        },
        synthesis_permissions::Env::new(&ws.cwd, &h.user, synthesis_permissions::Mode::Default)
            .with_project_root(&ws.root),
    );
    let denied = |p: &Path| {
        perms
            .check(
                "Read",
                &serde_json::json!({ "file_path": p }),
                synthesis_permissions::Mode::BypassPermissions,
            )
            .decision
            == synthesis_permissions::Decision::Deny
    };
    mention(&ws, &denied, p)
}

/// The line a refused pick leaves on screen.
pub fn refusal(p: &Path, why: &str) -> String {
    let name = p
        .file_name()
        .map_or_else(|| p.to_string_lossy(), |n| n.to_string_lossy());
    format!("attach {}: {why}", sanitize_for_display(&name))
}

/// `mentions` written into `value` at byte `cursor`, set off by spaces: the new text and cursor.
pub fn insert(value: &str, cursor: usize, mentions: &[String]) -> (String, usize) {
    let mut at = cursor.min(value.len());
    while !value.is_char_boundary(at) {
        at -= 1;
    }
    let (before, after) = value.split_at(at);
    let mut add = String::new();
    if !before.is_empty() && !before.ends_with(char::is_whitespace) {
        add.push(' ');
    }
    add.push_str(&mentions.join(" "));
    if !after.starts_with(char::is_whitespace) {
        add.push(' ');
    }
    (format!("{before}{add}{after}"), at + add.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(dir: &Path) -> WorkspaceContext {
        WorkspaceContext::open("w", dir, dir, &[], dir.join(".art"), "pg").unwrap()
    }

    #[test]
    fn a_mention_is_written_as_a_person_writes_it_and_the_rules_hold() {
        let t = tempfile::tempdir().unwrap();
        let dir = synthesis_core::canonicalize(t.path()).unwrap();
        let w = dir.join("w");
        std::fs::create_dir_all(w.join("src dir")).unwrap();
        for f in ["w/a.rs", "w/src dir/b.rs", "w/.env", "w/x.gif", "out.txt"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        std::fs::write(w.join("denied.txt"), "x").unwrap();
        let ws = ws(&w);
        let deny = |p: &Path| p.ends_with("denied.txt");
        let m = |p: &str| mention(&ws, &deny, &w.join(p));
        assert_eq!(m("a.rs").as_deref(), Ok("@a.rs"));
        assert_eq!(m("src dir").as_deref(), Ok("@\"src dir/\""));
        assert_eq!(m("src dir/b.rs").as_deref(), Ok("@\"src dir/b.rs\""));
        // and what is written is what the engine's expansion reads
        let expanded =
            synthesis_context::expand_mentions("@a.rs @\"src dir/\"", &ws, &Default::default());
        assert!(expanded.missing.is_empty() && expanded.text.contains("<directory"));
        assert!(m(".env").unwrap_err().contains("secret"));
        assert!(m("denied.txt").unwrap_err().contains("permission rule"));
        assert!(m("x.gif").unwrap_err().contains("PNG or JPEG"));
        assert!(m("gone").is_err());
        for p in [dir.join("out.txt"), w.join("../out.txt")] {
            assert!(
                mention(&ws, &deny, &p).unwrap_err().contains("outside"),
                "{p:?}"
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("out.txt"), w.join("link")).unwrap();
            std::os::unix::fs::symlink(w.join(".env"), w.join("innocent")).unwrap();
            std::fs::write(w.join("a\u{202e}b"), "x").unwrap();
            assert!(m("link").unwrap_err().contains("outside"));
            assert!(m("innocent").unwrap_err().contains("secret"));
            assert!(m("a\u{202e}b").unwrap_err().contains("name"));
        }
    }

    #[test]
    fn before_the_chat_starts_the_users_deny_rules_and_secrets_still_refuse() {
        let t = tempfile::tempdir().unwrap();
        let home = synthesis_core::canonicalize(t.path()).unwrap();
        let (synt, w) = (home.join(".synt"), home.join("proj"));
        std::fs::create_dir_all(&synt).unwrap();
        std::fs::create_dir_all(&w).unwrap();
        for f in ["ok.md", "private.md", "id_rsa"] {
            std::fs::write(w.join(f), "x").unwrap();
        }
        let env = synthesis_config::Env::from_pairs([
            ("HOME", home.to_str().unwrap()),
            ("SYNT_HOME", synt.to_str().unwrap()),
        ]);
        let m = |f: &str| mention_before_start(&env, &w, &w.join(f));
        std::fs::write(
            synt.join("settings.json"),
            r#"{"permissions":{"deny":["Read(private.md)"]}}"#,
        )
        .unwrap();
        assert_eq!(m("ok.md").as_deref(), Ok("@ok.md"));
        assert!(m("private.md").unwrap_err().contains("permission rule"));
        assert!(m("id_rsa").unwrap_err().contains("secret"));
        std::fs::write(synt.join("settings.json"), "{not json").unwrap();
        assert!(m("ok.md").unwrap_err().contains("settings"));
    }

    #[test]
    fn mentions_go_in_at_the_cursor_set_off_by_spaces() {
        let m = ["@a".to_string(), "@b/".to_string()];
        assert_eq!(insert("", 0, &m), ("@a @b/ ".into(), 7));
        assert_eq!(insert("see", 3, &m[..1]), ("see @a ".into(), 7));
        assert_eq!(insert("see  now", 4, &m[..1]), ("see @a now".into(), 6));
        // a cursor inside a character steps back to its start
        assert_eq!(insert("é", 1, &m[..1]).0, "@a é");
    }

    #[test]
    fn one_picker_for_both_where_the_platform_can() {
        let o = prompt_options(true, false);
        assert!(o.files && o.directories && o.multiple);
        let f = prompt_options(false, false);
        assert!(f.files && !f.directories);
        let d = prompt_options(false, true);
        assert!(!d.files && d.directories);
    }
}
