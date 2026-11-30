//! Which files a `{file:}` credential reference may read. The settings UI and the loader share it so a
//! reference cannot be pointed at another tool's secret store, a system file, a network path or something
//! that is not a small regular file (the loader checks again at use time, so a path that was fine when it
//! was saved and later became a link to `~/.ssh/id_rsa` is still refused).

use std::path::{Path, PathBuf};

/// Biggest credential file read.
pub const MAX_KEY_FILE: u64 = 4096;

fn norm(p: &Path) -> String {
    let n = p.to_string_lossy().replace('\\', "/").to_lowercase();
    // Windows verbatim forms (`\\?\C:\x`, `\\?\UNC\h\s`) name the same place as the plain form
    let n = match n.strip_prefix("//?/unc/") {
        Some(r) => format!("//{r}"),
        None => n.strip_prefix("//?/").map(str::to_string).unwrap_or(n),
    };
    // no trailing slash: a home of `/h/` or `/` must build `/h/.ssh` (and `/.ssh`), and `n[h.len()..]` must stay in bounds
    n.trim_end_matches('/').to_string()
}

/// A DOS device name (`CON`, `NUL.txt`, `COM1`, `CONIN$` ...) that a non-verbatim Windows path opens instead of a file.
fn windows_device(comp: &str) -> bool {
    let stem = comp
        .split(['.', ':'])
        .next()
        .unwrap_or("")
        .trim_end()
        .to_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|d| {
                matches!(d.chars().collect::<Vec<_>>()[..], [c] if ('1'..='9').contains(&c) || "\u{b9}\u{b2}\u{b3}".contains(c))
            })
        })
}

/// A UNC share (`//host/s`, `//?/UNC/host/s`) or a device path (`//./x`, `//?/GLOBALROOT/..`, `/dev/`): reading
/// it would contact a host or open a device. A verbatim DRIVE path (`//?/C:/Users/..`, what `canonicalize`
/// returns on Windows) is an ordinary local path.
fn network_or_device(slashed: &str) -> bool {
    let r = slashed.to_lowercase();
    if let Some(rest) = r.strip_prefix("//?/") {
        let drive = rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && rest.as_bytes().get(1) == Some(&b':');
        return !drive;
    }
    r.starts_with("//")
        || ["/dev/", "/proc/", "/sys/"]
            .iter()
            .any(|p| r.starts_with(p))
}

fn under(path: &str, dir: &str) -> bool {
    let d = dir.trim_end_matches('/');
    // an empty directory (a home of `/` or `""`) must not make every absolute path "inside" it
    !d.is_empty() && (path == d || path.strip_prefix(d).is_some_and(|r| r.starts_with('/')))
}

/// Paths under the user's home that hold other tools' credentials (matched as a folder, a file or, for
/// `.cargo/credentials`, a prefix: `credentials.toml`).
const SECRET_PATHS: [&str; 22] = [
    // the saved keys of the default synt home, also when `SYNT_HOME` points elsewhere
    ".synt/secrets",
    ".synt/secrets.json",
    ".ssh",
    ".aws",
    ".gnupg",
    ".config/gcloud",
    ".config/gh",
    ".kube",
    ".docker",
    ".azure",
    ".oci",
    ".password-store",
    "library/keychains",
    ".netrc",
    ".npmrc",
    ".git-credentials",
    ".pypirc",
    ".cargo/credentials",
    ".local/share/keyrings",
    // other coding agents' logins: never reused (ADR-011)
    ".claude/.credentials.json",
    ".claude.json",
    ".codex/auth.json",
];

/// Folders whose children are accounts' homes.
const ACCOUNT_ROOTS: [&str; 3] = ["/home", "/users", "c:/users"];

const SYSTEM_DIRS: [&str; 15] = [
    "/etc",
    "/proc",
    "/sys",
    "/dev",
    "/boot",
    "/root",
    "/var/root",
    "/usr",
    "/bin",
    "/sbin",
    "/private/etc",
    "/system",
    "/library",
    "c:/windows",
    "c:/programdata",
];

/// Files of the synt home itself that are state, not keys.
const HOME_STATE: [&str; 10] = [
    // saved keys: a `{file:}` on one would send it without its address binding
    "secrets",
    "secrets.json",
    "chain.key",
    "trust.key",
    "run",
    "synt.json",
    "settings.json",
    "auth.json",
    "state.json",
    "synt.db",
];

/// `Ok(path)`: `full` (made canonical when it exists) may be read as a credential. `strict_home`: under the
/// synt home only `keys/` is allowed (the form); otherwise only the state files are refused (the loader,
/// which keeps working setups like `~/.synt/mykey` as they were). Never touches a network path.
pub fn check_credential_file(
    full: &Path,
    home: &Path,
    user_home: &Path,
    strict_home: bool,
) -> Result<PathBuf, String> {
    let bad = |why: &str| Err(format!("file path: {why}"));
    let raw = full.to_string_lossy().replace('\\', "/");
    if network_or_device(&raw) {
        return bad("network and device paths are refused");
    }
    if raw.split('/').any(|c| c == "..") {
        return bad("no .. in the path");
    }
    // judged on the text so the rule is tested on every OS; a verbatim path (`//?/`) names the file itself
    let drive = raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && raw.as_bytes().get(1) == Some(&b':');
    if (cfg!(windows) || drive || full.to_string_lossy().contains('\\'))
        && !raw.starts_with("//?/")
        && raw.split('/').any(windows_device)
    {
        return bad("a Windows device name (CON, NUL, COM1, ...) is not a file");
    }
    let real = std::fs::canonicalize(full).ok();
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let homes = [norm(&canon(home)), norm(home)];
    let uhs = [norm(&canon(user_home)), norm(user_home)];
    // A synt home INSIDE an account dir (`/home/x/.synt`, `c:/users/x/appdata/local/temp/y`) is that account's own
    // place: its subtree is not "another account's home", and the secret stores of that account dir are guarded too.
    // A synt home that is the account root or above it (`/home`, `c:/users`, `/etc`) gets no such exemption.
    let account = |h: &String| {
        ACCOUNT_ROOTS.iter().find_map(|b| {
            let mut it = h.strip_prefix(&format!("{b}/"))?.split('/');
            let name = it.next().filter(|n| !n.is_empty())?;
            it.next().filter(|n| !n.is_empty())?;
            Some(format!("{b}/{name}"))
        })
    };
    let bases: Vec<String> = uhs
        .iter()
        .cloned()
        .chain(homes.iter().filter_map(account))
        .collect();
    for cand in std::iter::once(full).chain(real.as_deref()) {
        let n = norm(cand);
        if n.starts_with("//") {
            return bad("network and device paths are refused");
        }
        let own = uhs.iter().any(|u| under(&n, u));
        let secret = bases.iter().any(|u| {
            SECRET_PATHS.iter().any(|d| {
                let dir = format!("{u}/{d}");
                under(&n, &dir) || (d.ends_with("credentials") && n.starts_with(&dir))
            })
        });
        // another account's home (a key of someone else), a system folder or a secret store is refused BEFORE the
        // synt-home exemption: a synt home that contains them (`SYNT_HOME=$HOME`, `/home`, `/etc`) must not open them
        let in_account_home = homes.iter().any(|h| under(&n, h) && account(h).is_some());
        let other_home = ACCOUNT_ROOTS
            .iter()
            .any(|b| n.strip_prefix(&format!("{b}/")).is_some() && !own && !in_account_home);
        if secret || other_home || SYSTEM_DIRS.iter().any(|d| under(&n, d)) {
            return bad("that location holds credentials or system files; use a file of its own");
        }
        if let Some(h) = homes.iter().find(|h| under(&n, h)) {
            let rel = n[h.len()..].trim_start_matches('/').to_string();
            let first = rel.split('/').next().unwrap_or("");
            let keys = first == "keys";
            if (strict_home && !keys) || HOME_STATE.contains(&first) {
                return bad("under the synt home only files of the keys/ folder can hold a key");
            }
        }
    }
    if let Some(r) = &real {
        let m = std::fs::metadata(r).map_err(|_| "file path: not readable".to_string())?;
        if !m.is_file() || m.len() > MAX_KEY_FILE {
            return bad("must be a regular file of at most 4 KB");
        }
    }
    Ok(real.unwrap_or_else(|| full.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_home_does_not_make_every_path_inside_it() {
        assert!(!under("/users/x/.ssh/id_rsa", ""));
        assert!(!under("/users/x/.ssh/id_rsa", "/"));
        assert!(under("/a/b", "/a"));
    }

    #[test]
    fn a_home_with_a_trailing_slash_or_the_root_still_guards_the_secret_stores() {
        let ssh = |h: &str, p: &str, sh: &str| {
            check_credential_file(Path::new(p), Path::new(sh), Path::new(h), false)
        };
        // `/h/` used to build `/h//.ssh`, which never matched
        assert!(ssh("/zz/me/", "/zz/me/.ssh/id_rsa", "/zz/me/.synt").is_err());
        assert!(ssh("/zz/me", "/zz/me/.ssh/id_rsa", "/zz/me/.synt/").is_err());
        // HOME=/: the store is `/.ssh`
        assert!(ssh("/", "/.ssh/id_rsa", "/zz/.synt").is_err());
        assert!(ssh("/", "/zz/plain/key", "/zz/.synt").is_ok());
        // a trailing-slash home that does not exist, and a path equal to it without the slash: no panic
        assert!(ssh("/zz/none/", "/zz/none", "/zz/none/").is_ok());
        assert!(!under("/a", "") && norm(Path::new("/")).is_empty());
    }

    #[test]
    fn a_synt_home_inside_other_accounts_or_system_folders_opens_nothing_of_theirs() {
        let ck = |p: &str, sh: &str| {
            check_credential_file(Path::new(p), Path::new(sh), Path::new("/home/me"), false)
        };
        assert!(ck("/home/bob/.ssh/id_rsa", "/home").is_err());
        assert!(ck("/home/bob/notes", "/home").is_err());
        assert!(ck("/etc/shadow", "/etc").is_err());
        assert!(ck("/home/me/.synt/mykey", "/home/me/.synt").is_ok());
        assert!(ck("/home/me/.synt/secrets/0a.json", "/home/me/.synt").is_err());
        assert!(ck("/home/me/.synt/secrets/0a.json", "/srv/other-synt").is_err());
    }

    #[test]
    fn a_synt_home_inside_an_account_dir_is_not_another_account_but_one_above_it_is() {
        let ck = |p: &str, sh: &str, uh: &str| {
            check_credential_file(Path::new(p), Path::new(sh), Path::new(uh), true)
        };
        let t = "c:/users/runneradmin/appdata/local/temp/x";
        assert!(ck(&format!("{t}/keys/acme"), t, "d:/other").is_ok());
        assert!(ck(&format!("{t}/../x/keys/acme"), t, "d:/other").is_err());
        // secret stores of the account that holds the synt home
        assert!(ck("c:/users/runneradmin/.ssh/id_rsa", t, "d:/other").is_err());
        assert!(ck("/home/me/.synt/keys/k", "/home/me/.synt", "/elsewhere").is_ok());
        assert!(ck("/home/me/.aws/credentials", "/home/me/.synt", "/elsewhere").is_err());
        for other in [
            ".claude/.credentials.json",
            ".claude.json",
            ".codex/auth.json",
        ] {
            let p = format!("/home/me/{other}");
            assert!(ck(&p, "/home/me/.synt", "/home/me").is_err(), "{p}");
        }
        // the account root or above it, or a system folder: no exemption
        assert!(ck("c:/users/bob/.ssh/id_rsa", "c:/users", "d:/other").is_err());
        assert!(ck("/home/bob/.ssh/id_rsa", "/home", "/home/me").is_err());
        assert!(ck("/Users/bob/.ssh/id_rsa", "/Users", "/Users/me").is_err());
        assert!(ck("/etc/passwd", "/etc", "/home/me").is_err());
        // SYNT_HOME == $HOME
        assert!(ck("/home/me/.ssh/id_rsa", "/home/me", "/home/me").is_err());
    }

    #[test]
    fn dos_device_names_are_refused_in_windows_style_paths() {
        let ok = |p: &str| {
            check_credential_file(
                Path::new(p),
                Path::new(r"C:\h\.synt"),
                Path::new(r"C:\h"),
                false,
            )
        };
        for bad in [
            r"C:\h\NUL",
            r"C:\h\con.txt",
            r"C:\h\COM1",
            r"C:\h\lpt9.log",
            r"C:\h\CONIN$",
            r"C:\h\nul .txt",
            r"C:\h\NUL:",
            r"C:\h\com1:",
            r"C:\h\NUL:x",
            "c:/h/Aux",
            r"\\?\C:\h\ok\..\x",
        ] {
            assert!(ok(bad).is_err(), "{bad}");
        }
        for fine in [
            r"C:\h\COM0",
            r"C:\h\COM10",
            r"C:\h\console.txt",
            r"C:\h\nulx",
            r"\\?\C:\h\NUL",
        ] {
            assert!(ok(fine).is_ok(), "{fine}");
        }
        // a POSIX file may be called con
        assert!(
            check_credential_file(
                Path::new("/zz/con"),
                Path::new("/zz/.synt"),
                Path::new("/zz"),
                false
            )
            .is_ok()
                || cfg!(windows)
        );
    }

    #[test]
    fn windows_verbatim_forms_match_the_plain_ones() {
        assert_eq!(norm(Path::new(r"\\?\C:\Windows\x")), "c:/windows/x");
        assert_eq!(norm(Path::new(r"\\?\UNC\Srv\Share")), "//srv/share");
    }

    #[test]
    fn a_synt_home_that_contains_the_secret_stores_does_not_open_them() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/id_rsa"), "k").unwrap();
        std::fs::write(home.join("mykey"), "k").unwrap();
        // SYNT_HOME == the user's home
        assert!(check_credential_file(&home.join(".ssh/id_rsa"), &home, &home, false).is_err());
        assert!(check_credential_file(&home.join("mykey"), &home, &home, false).is_ok());
    }

    /// Literal Windows strings, judged without a Windows machine (the paths do not exist here).
    #[test]
    fn windows_paths_verbatim_drive_ok_unc_device_and_secrets_refused() {
        let home = Path::new(r"C:\Users\runner\.synt");
        let uh = Path::new(r"C:\Users\runner");
        let ok = |p: &str, strict| check_credential_file(Path::new(p), home, uh, strict);
        // what canonicalize returns for an ordinary path
        assert!(ok(r"\\?\C:\Users\runner\.synt\keys\k", true).is_ok());
        assert!(ok(r"\\?\C:\Users\runner\.synt\mykey", false).is_ok());
        assert!(ok(r"\\?\C:\Users\runner\.synt\mykey", true).is_err());
        assert!(ok(r"C:\Users\runner\secrets\k.txt", true).is_ok());
        assert!(ok("//?/c:/users/runner/secrets/k.txt", true).is_ok());
        for bad in [
            r"\\?\C:\Users\runner\.ssh\id_rsa",
            r"\\?\C:\Users\runner\.synt\chain.key",
            r"\\?\UNC\srv\share\k",
            r"\\?\unc\srv\share\k",
            r"\\?\GLOBALROOT\Device\x",
            r"\\?\Volume{1234}\k",
            r"\\.\pipe\x",
            r"\\srv\share\k",
            "//srv/share/k",
            "//?/c:/users/other/k",
            r"C:\Users\other\k",
            r"\\?\C:\Windows\system32\k",
        ] {
            assert!(ok(bad, false).is_err(), "{bad}");
        }
        assert!(
            network_or_device("//?/unc/h/s")
                && network_or_device("//./c:/x")
                && !network_or_device("//?/c:/x")
        );
    }
}
