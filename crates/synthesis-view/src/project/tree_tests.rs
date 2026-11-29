use super::*;
use std::process::Command;

fn env() -> Env {
    Env::from_pairs([(
        "PATH",
        Env::from_process()
            .get("PATH")
            .unwrap_or_default()
            .to_string(),
    )])
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn write(w: &Path, p: &str, s: &str) {
    let p = w.join(p);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn read_with(w: &Path, dir: &str, l: &Listing, secrets: &SecretPolicy) -> Option<DirList> {
    read_dir(w, w, dir, l, secrets, &AtomicBool::new(false), &mut |_| {})
}

fn read(w: &Path, dir: &str, l: &Listing) -> Option<DirList> {
    read_with(w, dir, l, &SecretPolicy::default())
}

fn names(l: &DirList) -> Vec<&str> {
    l.entries.iter().map(|e| &*e.name).collect()
}

/// The tree with every directory of `open` read: the rows as `depth name` (a line of text as it is).
fn rows(w: &Path, l: &Listing, open: &[&str]) -> Vec<String> {
    let mut dirs = HashMap::new();
    for d in [""].into_iter().chain(open.iter().copied()) {
        let list = read(w, d, l).map(Arc::new);
        dirs.insert(d.to_string(), DirState { list, error: None });
    }
    let open = open.iter().map(|s| s.to_string()).collect();
    let v = Visible::new(&dirs, &open, &[]);
    (0..v.len())
        .map(|i| match v.row(i).unwrap() {
            Row::Entry { depth, entry, .. } => format!("{depth} {}", entry.name),
            Row::Note { text, .. } => text.to_string(),
        })
        .collect()
}

#[test]
fn folders_first_natural_and_case_insensitive() {
    let mut v = [
        "f10", "F2", "f1", "a", "B", "f02", "x9y10", "x9y9", "Zed", "éb", "Éa",
    ];
    v.sort_unstable_by(|a, b| natural_cmp(a, b));
    assert_eq!(
        v,
        [
            "a", "B", "f1", "F2", "f02", "f10", "x9y9", "x9y10", "Zed", "Éa", "éb"
        ]
    );
    assert!(natural_cmp("a", "A").is_ne(), "the order is total");
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    for p in ["b10.txt", "B2.txt", "zdir/x", "Adir/x"] {
        write(w, p, "");
    }
    let l = read(w, "", &Listing::default()).unwrap();
    assert_eq!(names(&l), ["Adir", "zdir", "B2.txt", "b10.txt"]);
    for (i, n) in names(&l).iter().enumerate() {
        assert_eq!(l.position(n), Some(i));
    }
}

#[test]
fn a_huge_directory_shows_every_entry_in_order_with_no_cut_and_no_label() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    std::fs::create_dir_all(w.join("target")).unwrap();
    for i in 0..12_000 {
        std::fs::write(w.join(format!("target/f{i}")), "").unwrap();
    }
    let mut partial = vec![];
    let list = read_dir(
        w,
        w,
        "target",
        &Listing::default(),
        &SecretPolicy::default(),
        &AtomicBool::new(false),
        &mut |p| partial.push((p.entries.len(), p.complete)),
    )
    .unwrap();
    // handed out while it is read, then whole
    assert_eq!(partial, [(2000, false), (4000, false), (8000, false)]);
    assert!(list.complete && list.odd == 0);
    let r = rows(w, &Listing::default(), &["target"]);
    assert_eq!(r.len(), 1 + 12_000);
    assert_eq!(r[0], "0 target");
    assert!(
        (0..12_000).all(|i| r[i + 1] == format!("1 f{i}")),
        "in order"
    );
    assert!(
        !r.iter()
            .any(|r| r.contains("more") || r.contains("generated"))
    );
}

#[test]
fn rows_follow_what_is_open_and_a_path_finds_its_row() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    for p in ["a/b/c.txt", "a/d.txt", "e/f.txt", "g.txt"] {
        write(w, p, "");
    }
    let l = Listing::default();
    assert_eq!(rows(w, &l, &[]), ["0 a", "0 e", "0 g.txt"]);
    // `a/b` stays open under a closed `a`: nothing of it shows
    assert_eq!(rows(w, &l, &["a/b"]), ["0 a", "0 e", "0 g.txt"]);
    assert_eq!(
        rows(w, &l, &["a", "a/b", "e"]),
        [
            "0 a", "1 b", "2 c.txt", "1 d.txt", "0 e", "1 f.txt", "0 g.txt"
        ]
    );
    let dirs: HashMap<String, DirState> = ["", "a", "a/b"]
        .map(|d| {
            let list = read(w, d, &l).map(Arc::new);
            (d.to_string(), DirState { list, error: None })
        })
        .into();
    // `e` is open and not read yet
    let open = ["a", "a/b", "e"].map(String::from).into();
    let v = Visible::new(&dirs, &open, &["note".into()]);
    for i in 0..v.len() {
        if let Some(p) = v.path(i) {
            assert_eq!(v.index_of(&p), Some(i), "{p}");
        }
    }
    assert_eq!(v.index_of("e/f.txt"), None);
    assert!(matches!(v.row(0), Some(Row::Note { .. })));
    assert!(matches!(v.row(6), Some(Row::Note { text, depth: 1 }) if text.contains("reading")));
    assert!(v.row(v.len()).is_none());
}

#[test]
fn ignored_entries_are_listed_and_marked_but_ignored_secrets_stay_hidden() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    git(w, &["init", "-q"]);
    write(w, ".gitignore", "target/\n*.log\n.env\nlocal/\n*.pfx\n");
    for p in [
        "target/debug/o.o",
        "target/.env",
        "target/id_rsa",
        "target/.aws/config",
        "a.log",
        ".env",
        "local/denied.txt",
        "local/ok.txt",
        "src/main.rs",
        "src/.env.production",
        "k.pfx",
    ] {
        write(w, p, "x");
    }
    git(w, &["add", ".gitignore", "src/main.rs"]);
    let g = git_listing(w, &env(), true);
    assert!(g.listing.git && g.refused.is_none(), "{g:?}");
    let (deny, diag) = synthesis_core::secret_policy::DenyList::new(
        &["local/denied.txt".to_string()],
        None,
        Some(w),
        synthesis_core::PathPolicy::NATIVE,
    );
    assert!(diag.is_empty(), "{diag:?}");
    let secrets = SecretPolicy::new(deny);
    let l = &g.listing;
    let list = |d: &str| read_with(w, d, l, &secrets).unwrap();
    let top = list("");
    assert_eq!(
        names(&top),
        ["local", "src", "target", ".gitignore", "a.log"],
        "ignored .env and key file stay hidden"
    );
    let ignored = |n: &str| top.entries[top.position(n).unwrap()].ignored;
    assert!(ignored("target") && ignored("a.log") && ignored("local") && !ignored("src"));
    // everything below an ignored folder is ignored, and its secrets are hidden too
    let t = list("target");
    assert_eq!(names(&t), ["debug"]);
    assert!(list("target/debug").entries[0].ignored);
    assert_eq!(names(&list("local")), ["ok.txt"], "the deny pattern");
    // not ignored: listed by name as before (the preview refuses it)
    assert_eq!(names(&list("src")), [".env.production", "main.rs"]);
    // search hides exactly the same
    let mut found = vec![];
    search(
        w,
        w,
        "e",
        &g.listing,
        &secrets,
        &AtomicBool::new(false),
        &mut |h, _| found.extend(h.into_iter().map(|h| h.path)),
    );
    for p in ["target/.env", ".env", "local/denied.txt", "k.pfx"] {
        assert!(!found.iter().any(|f| f == p), "{p}: {found:?}");
    }
    assert!(
        found.contains(&"src/.env.production".to_string()),
        "{found:?}"
    );
}

#[cfg(unix)]
#[test]
fn links_are_listed_as_links_and_never_entered_even_in_a_loop() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path().join("w");
    let out = d.path().join("out");
    write(&out, "secret.txt", "x");
    write(&w, "sub/a.rs", "x");
    std::os::unix::fs::symlink(&out, w.join("escape")).unwrap();
    std::os::unix::fs::symlink(&w, w.join("sub/loop")).unwrap();
    std::os::unix::fs::symlink(w.join("sub"), w.join("alias")).unwrap();
    let l = Listing::default();
    let top = read(&w, "", &l).unwrap();
    for n in ["escape", "alias"] {
        let e = &top.entries[top.position(n).unwrap()];
        assert!(e.link && !e.dir, "{e:?}");
    }
    let sub = read(&w, "sub", &l).unwrap();
    assert_eq!(names(&sub), ["a.rs", "loop"]);
    assert!(sub.entries[1].link && !sub.entries[1].dir);
    for bad in [
        "escape",
        "alias",
        "escape/x",
        "sub/loop",
        "..",
        "sub/../..",
        ".git",
        ".GIT",
    ] {
        assert!(read(&w, bad, &l).is_none(), "{bad}");
    }
    // opening a link changes nothing, and the search ends
    assert_eq!(
        rows(&w, &l, &["sub/loop"]),
        ["0 sub", "0 alias", "0 escape"]
    );
    let mut found = vec![];
    let end = search(
        &w,
        &w,
        "",
        &l,
        &SecretPolicy::default(),
        &AtomicBool::new(false),
        &mut |h, _| found.extend(h.into_iter().map(|h| h.path)),
    );
    assert_eq!(end.scanned, 5);
    assert!(!found.iter().any(|f| f.contains("secret")), "{found:?}");
}

/// Names and paths of what [`search`] finds for the empty query (everything shown).
fn all_found(w: &Path, ws: &Path, l: &Listing, secrets: &SecretPolicy) -> Vec<String> {
    let mut found = vec![];
    search(
        w,
        ws,
        "",
        l,
        secrets,
        &AtomicBool::new(false),
        &mut |h, _| found.extend(h.into_iter().map(|h| h.path)),
    );
    found
}

#[cfg(unix)]
#[test]
fn an_ignored_link_to_a_secret_or_into_a_credential_folder_stays_hidden() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path().join("w");
    let out = d.path().join("out");
    write(&out, ".aws/config", "x");
    write(&w, ".env", "x");
    write(&w, ".aws/config", "x");
    write(&w, "plain.txt", "x");
    git(&w, &["init", "-q"]);
    write(&w, ".gitignore", "lnk_*\nbuild/\n");
    std::fs::create_dir(w.join("build")).unwrap();
    for (to, at) in [
        (w.join(".env"), "lnk_env"),
        (w.join(".aws"), "lnk_aws"),
        (w.join(".aws/config"), "lnk_config"),
        (out.join(".aws"), "lnk_outside"),
        (w.join(".env"), "build/inside"),
        (w.join("plain.txt"), "lnk_plain"),
    ] {
        std::os::unix::fs::symlink(to, w.join(at)).unwrap();
    }
    let g = git_listing(&w, &env(), true);
    let sp = SecretPolicy::default();
    let top = read(&w, "", &g.listing).unwrap();
    assert!(top.position("lnk_plain").is_some());
    for n in ["lnk_env", "lnk_aws", "lnk_config", "lnk_outside"] {
        assert!(top.position(n).is_none(), "{n}: {:?}", names(&top));
    }
    assert!(names(&read(&w, "build", &g.listing).unwrap()).is_empty());
    let found = all_found(&w, &w, &g.listing, &sp);
    assert!(found.contains(&"lnk_plain".to_string()));
    for n in [
        "lnk_env",
        "lnk_aws",
        "lnk_config",
        "lnk_outside",
        "build/inside",
    ] {
        assert!(!found.contains(&n.to_string()), "{n}: {found:?}");
    }
}

#[test]
fn a_folder_below_the_workspace_has_its_own_status_paths_and_the_workspace_patterns() {
    let d = tempfile::tempdir().unwrap();
    let top = d.path();
    git(top, &["init", "-q"]);
    write(top, ".gitignore", "*.log\n");
    write(top, "pkg/src/a.rs", "one\n");
    write(top, "other/b.rs", "one\n");
    git(top, &["add", "."]);
    git(top, &["commit", "-qm", "x"]);
    write(top, "pkg/src/a.rs", "two\n");
    write(top, "other/b.rs", "two\n");
    for p in ["pkg/vault/k.log", "pkg/ok.log", "pkg/secrets/data.log"] {
        write(top, p, "x");
    }
    let sub = top.join("pkg");
    let g = git_listing(&sub, &env(), true);
    assert_eq!(
        g.listing.status.get("src/a.rs"),
        Some(&'M'),
        "{:?}",
        g.listing
    );
    assert!(!g.listing.status.keys().any(|p| p.contains("b.rs")));
    assert!(g.listing.is_ignored("ok.log"));
    // a pattern written for the workspace holds in a folder below it
    let (deny, _) = synthesis_core::secret_policy::DenyList::new(
        &["pkg/vault/**".to_string()],
        None,
        Some(top),
        synthesis_core::PathPolicy::NATIVE,
    );
    let sp = SecretPolicy::new(deny);
    let found = all_found(&sub, top, &g.listing, &sp);
    assert!(found.contains(&"ok.log".to_string()), "{found:?}");
    assert!(!found.contains(&"vault/k.log".to_string()), "{found:?}");
    assert!(
        !found.contains(&"secrets/data.log".to_string()),
        "{found:?}"
    );
    // a folder that is itself ignored: everything in it is
    write(top, ".gitignore", "pkg/\n");
    git(top, &["rm", "-rq", "--cached", "pkg"]);
    let g = git_listing(&sub, &env(), true);
    assert!(g.listing.is_ignored("src/a.rs"), "{:?}", g.listing);
}

#[test]
fn a_deleted_tracked_file_and_a_changed_one_are_listed_and_their_parents_open() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    git(w, &["init", "-q"]);
    for p in ["src/a.rs", "src/gone.rs", "src/deep/b.rs", "top.txt"] {
        write(w, p, "one\n");
    }
    git(w, &["add", "."]);
    git(w, &["commit", "-qm", "x"]);
    write(w, "src/deep/b.rs", "two\n");
    std::fs::remove_file(w.join("src/gone.rs")).unwrap();
    let g = git_listing(w, &env(), true);
    assert_eq!(changed_dirs(&g.listing), ["src", "src/deep"]);
    let src = read(w, "src", &g.listing).unwrap();
    let seen: Vec<_> = src.entries.iter().map(|e| (&*e.name, e.status)).collect();
    assert_eq!(
        seen,
        [("deep", None), ("a.rs", None), ("gone.rs", Some('D'))]
    );
    assert_eq!(
        read(w, "src/deep", &g.listing).unwrap().entries[0].status,
        Some('M')
    );
    // untrusted: no git at all
    assert_eq!(git_listing(w, &env(), false), GitListing::default());
}

#[test]
fn fifty_thousand_deleted_files_in_one_directory_are_listed_in_linear_time() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    for i in 0..2000 {
        write(w, &format!("d/live{i}"), "");
    }
    let mut l = Listing::default();
    for i in 0..50_000 {
        l.status.insert(format!("d/gone{i}"), 'D');
    }
    // a deleted file that is still on the disk is listed once
    l.status.insert("d/live7".into(), 'D');
    let t = Instant::now();
    let c = read(w, "d", &l).unwrap();
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert_eq!(c.entries.len(), 52_000);
}

// Windows cannot create a file name with a control character
#[cfg(unix)]
#[test]
fn a_name_that_cannot_be_shown_as_it_is_is_counted_and_said() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    write(w, "ok.txt", "");
    write(w, "bad\u{1b}[31mname", "");
    let r = rows(w, &Listing::default(), &[]);
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r[0] == "0 ok.txt" && r[1].contains("1 not shown"), "{r:?}");
}

#[test]
fn a_cancelled_read_and_search_give_nothing_and_a_changed_folder_has_a_new_mtime() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    for i in 0..3000 {
        write(w, &format!("d/f{i}"), "");
    }
    // cancelled from inside, as a collapse does while the read goes on
    let cancel = AtomicBool::new(false);
    let r = read_dir(
        w,
        w,
        "d",
        &Listing::default(),
        &SecretPolicy::default(),
        &cancel,
        &mut |_| cancel.store(true, Ordering::Relaxed),
    );
    assert!(r.is_none());
    let mut reports = 0;
    let end = search(
        w,
        w,
        "f",
        &Listing::default(),
        &SecretPolicy::default(),
        &cancel,
        &mut |_, _| reports += 1,
    );
    assert_eq!((end.scanned, reports), (0, 0));
    let before = read(w, "d", &Listing::default()).unwrap().mtime;
    assert_eq!(dir_mtime(w, "d"), before);
    std::thread::sleep(Duration::from_millis(20));
    write(w, "d/new", "");
    assert_ne!(dir_mtime(w, "d"), before);
}

#[test]
fn search_finds_names_everywhere_but_version_control_and_says_when_it_stops() {
    let d = tempfile::tempdir().unwrap();
    let w = d.path();
    for p in [
        "Main.rs",
        "a/b/c/domain.txt",
        "node_modules/x/main.js",
        ".git/main",
        ".hg/main",
        "mainframe/y",
    ] {
        write(w, p, "");
    }
    let all = |q: &str| {
        let mut found = vec![];
        let end = search(
            w,
            w,
            q,
            &Listing::default(),
            &SecretPolicy::default(),
            &AtomicBool::new(false),
            &mut |h, _| found.extend(h.into_iter().map(|h| h.path)),
        );
        (found, end)
    };
    let (found, end) = all("MAIN");
    // nearest the top first
    assert_eq!(
        found,
        [
            "Main.rs",
            "mainframe",
            "node_modules/x/main.js",
            "a/b/c/domain.txt"
        ]
    );
    assert!(!end.capped && end.unread == 0);
    assert_eq!(all("x/ma").0, ["node_modules/x/main.js"]);
    for i in 0..MAX_HITS + 5 {
        std::fs::write(w.join(format!("a/hit{i}")), "").unwrap();
    }
    let (found, end) = all("hit");
    assert!(end.capped && found.len() == MAX_HITS, "{}", found.len());
}

/// The synthetic tree of [`explorer_bench`]: `src/` (1 000 tracked files, 100 of them modified), `big/` (100 000
/// files), an ignored `node_modules/` (400 folders of 1 000 files) and 60 nested folders under `deep/`.
fn bench_tree(w: &Path) {
    write(w, ".gitignore", "node_modules/\n");
    git(w, &["init", "-q"]);
    for d in 0..100 {
        for i in 0..10 {
            write(w, &format!("src/m{d}/f{i}.rs"), "x\n");
        }
    }
    git(w, &["add", "."]);
    git(w, &["commit", "-qm", "x"]);
    for d in 0..100 {
        write(w, &format!("src/m{d}/f0.rs"), "y\n");
    }
    std::fs::create_dir_all(w.join("big")).unwrap();
    for i in 0..100_000 {
        std::fs::write(w.join(format!("big/file{i}.txt")), "").unwrap();
    }
    for p in 0..400 {
        let q = w.join(format!("node_modules/pkg{p}"));
        std::fs::create_dir_all(&q).unwrap();
        for i in 0..1000 {
            std::fs::write(q.join(format!("i{i}.js")), "").unwrap();
        }
    }
    let mut d = "deep".to_string();
    for _ in 0..60 {
        d.push_str("/d");
        write(w, &format!("{d}/leaf.txt"), "");
    }
}

/// Timings on 500 000 files (minutes to make). Run with
/// `cargo test --release -p synthesis-view explorer_bench -- --ignored --nocapture`; `SYNT_BENCH_TREE` names
/// where the tree is kept between runs.
#[test]
#[ignore = "a benchmark"]
fn explorer_bench() {
    let keep = Env::from_process()
        .get("SYNT_BENCH_TREE")
        .map(PathBuf::from);
    let temp = tempfile::tempdir().unwrap();
    let w = keep.unwrap_or_else(|| temp.path().join("tree"));
    if !w.join(".git").exists() {
        bench_tree(&w);
    }
    let rss = || {
        Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    for _ in 0..2 {
        let before = rss();
        let t = Instant::now();
        let g = git_listing(&w, &env(), true);
        println!("git status + mapping: {:?}", t.elapsed());
        let l = &g.listing;
        let t = Instant::now();
        let mut dirs = HashMap::new();
        let open = changed_dirs(l);
        for d in [""].into_iter().chain(open.iter().map(String::as_str)) {
            let list = read(&w, d, l).map(Arc::new);
            dirs.insert(d.to_string(), DirState { list, error: None });
        }
        println!(
            "read root + {} changed parents: {:?}",
            open.len(),
            t.elapsed()
        );
        let t = Instant::now();
        let mut first = None;
        let big = read_dir(
            &w,
            &w,
            "big",
            l,
            &SecretPolicy::default(),
            &AtomicBool::new(false),
            &mut |_| {
                first.get_or_insert_with(|| t.elapsed());
            },
        )
        .unwrap();
        println!(
            "expand big: first rows {first:?}, all {} entries {:?}",
            big.entries.len(),
            t.elapsed()
        );
        dirs.insert(
            "big".into(),
            DirState {
                list: Some(Arc::new(big)),
                error: None,
            },
        );
        let t = Instant::now();
        let n = read(&w, "node_modules/pkg0", l).unwrap().entries.len();
        println!("expand node_modules/pkg0 ({n}, ignored): {:?}", t.elapsed());
        let mut open: HashSet<String> = open.into_iter().collect();
        open.insert("big".into());
        let t = Instant::now();
        let v = Visible::new(&dirs, &open, &[]);
        println!("rows model ({} rows): {:?}", v.len(), t.elapsed());
        let t = Instant::now();
        for i in 50_000..50_040 {
            v.path(i);
        }
        let at = v.index_of("big/file70000.txt");
        println!("40 rows + find a path ({at:?}): {:?}", t.elapsed());
        println!("rss KB before {before:?} after {:?}", rss());
        let t = Instant::now();
        for d in &open {
            dir_mtime(&w, d);
        }
        println!(
            "unchanged check of {} open folders: {:?}",
            open.len(),
            t.elapsed()
        );
        let (t, mut first, mut n) = (Instant::now(), None, 0);
        let end = search(
            &w,
            &w,
            "file999",
            l,
            &SecretPolicy::default(),
            &AtomicBool::new(false),
            &mut |h, _| {
                if !h.is_empty() {
                    first.get_or_insert_with(|| t.elapsed());
                }
                n += h.len();
            },
        );
        println!(
            "search: first results {first:?}, {n} matches in {} entries {:?}",
            end.scanned,
            t.elapsed()
        );
    }
}
