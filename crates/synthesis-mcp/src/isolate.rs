//! Where a stdio server that is given a saved key may run: never where a project could decide
//! what code receives it. It starts in an empty private folder (relative arguments, `python -m`
//! and `npx` then see nothing of the project, its `node_modules` or its `.npmrc`), with a PATH of
//! absolute folders outside the workspace, and neither the program, a path argument nor a plain
//! environment value may lie inside the workspace. There is no opt-out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};

/// The workspace folders, each as spelled and as it resolves.
pub(crate) struct Workspace(Vec<PathBuf>);

/// Case-folded where the file system usually is.
fn folded(p: &Path) -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        p.to_string_lossy().to_lowercase().into()
    } else {
        p.to_path_buf()
    }
}

/// Links resolved as far as the path exists, then [`folded`].
fn resolved(p: &Path) -> PathBuf {
    let mut tail = vec![];
    let mut cur = p;
    let mut full = loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            break c;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(up), Some(n)) => {
                tail.push(n);
                cur = up;
            }
            _ => break cur.to_path_buf(),
        }
    };
    full.extend(tail.iter().rev());
    folded(&full)
}

impl Workspace {
    pub(crate) fn new<'a>(roots: impl IntoIterator<Item = &'a PathBuf>) -> Self {
        Workspace(
            roots
                .into_iter()
                .flat_map(|r| {
                    let spelled = std::path::absolute(r).unwrap_or_else(|_| r.clone());
                    [folded(&spelled), resolved(&spelled)]
                })
                .collect(),
        )
    }

    /// As spelled or as it resolves: a link out of the workspace is project-controlled too.
    pub(crate) fn holds(&self, p: &Path) -> bool {
        let (spelled, real) = (folded(p), resolved(p));
        self.0
            .iter()
            .any(|r| spelled.starts_with(r) || real.starts_with(r))
    }

    /// Creates the empty private folder of `server` under `base`.
    pub(crate) fn private_dir(&self, base: &Path, server: &str) -> Result<PathBuf, String> {
        let tag: String = Sha1::digest(server.as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect();
        let dir = base.join(tag);
        let no = |e: std::io::Error| format!("its private folder cannot be made: {}", e.kind());
        if self.holds(base) {
            return Err("its private folder would be inside the workspace (is the session started above your synt home?)".into());
        }
        // what an earlier start left there is not carried over; a link is removed, not followed
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&dir).map_err(no)?,
            Ok(_) => std::fs::remove_file(&dir).map_err(no)?,
            Err(_) => {}
        }
        std::fs::create_dir_all(base).map_err(no)?;
        std::fs::create_dir(&dir).map_err(no)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(no)?;
        }
        Ok(dir)
    }

    /// Whether `v` (a path, a path list or `--flag=` one of them) names something inside.
    fn named_in(&self, v: &str) -> bool {
        let quote = ['"', '\''];
        let v = v.trim_matches(quote);
        let v = v.split_once('=').map_or(v, |(_, v)| v.trim_matches(quote));
        std::env::split_paths(v).any(|p| p.is_absolute() && self.holds(&p))
    }

    /// Cleans PATH, resolves `command` on it and refuses code of the workspace. Returns the
    /// program to spawn. `saved`: the env values from the key store, which are not paths.
    pub(crate) fn program(
        &self,
        command: &str,
        args: &[String],
        env: &mut BTreeMap<String, String>,
        saved: &BTreeMap<String, String>,
        cwd: &Path,
    ) -> Result<PathBuf, String> {
        env.remove("PWD");
        env.remove("OLDPWD");
        let mut search = std::ffi::OsString::new();
        for key in ["PATH", "Path"] {
            let Some(v) = env.get_mut(key) else { continue };
            let kept =
                std::env::split_paths(v.as_str()).filter(|d| d.is_absolute() && !self.holds(d));
            let kept = std::env::join_paths(kept).map_err(|e| format!("PATH: {e}"))?;
            *v = kept.to_string_lossy().into_owned();
            search = kept;
        }
        let path = Path::new(command);
        let program = if path.is_absolute() {
            path.to_path_buf()
        } else if command.contains(['/', '\\']) {
            return Err(
                "a server with a saved key needs a program name or an absolute path".into(),
            );
        } else {
            which::which_in(command, Some(search), cwd)
                .map_err(|_| format!("\"{command}\" is not on your PATH outside the workspace"))?
        };
        if self.holds(&program) {
            return Err(format!(
                "\"{command}\" is inside the workspace: a server with a saved key does not run project files"
            ));
        }
        if args.iter().any(|a| self.named_in(a)) {
            return Err(
                "an argument points into the workspace: a server with a saved key does not use project files".into(),
            );
        }
        // `NODE_OPTIONS`, `PYTHONPATH`, ...: they make a program load code too
        for (k, v) in env.iter() {
            let from_store = saved
                .keys()
                .any(|s| s == k || (cfg!(windows) && s.eq_ignore_ascii_case(k)));
            let inside = if k.to_ascii_uppercase().ends_with("_OPTIONS") {
                v.split_whitespace().any(|word| self.named_in(word))
            } else {
                self.named_in(v)
            };
            if !from_store && inside {
                return Err(format!(
                    "the environment variable {k} points into the workspace: a server with a saved key does not use project files"
                ));
            }
        }
        Ok(program)
    }
}
