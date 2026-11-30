//! Every key the loaders accept has a field in the schema (docs/specs/settings-ui.md, slice 8).
//! The keys are read from the loaders' own sources, so a new one fails here until it has a field.

use synthesis_settings_ui::SettingsSchema;

/// The source between `from` and the first `to` after it.
fn body<'a>(src: &'a str, from: &str, to: &str) -> &'a str {
    let i = src.find(from).unwrap_or_else(|| panic!("{from}"));
    let rest = &src[i..];
    &rest[..rest.find(to).unwrap_or_else(|| panic!("{to}"))]
}

/// The string literals that follow one of `before` (spaces and line breaks between ignored).
fn literals(src: &str, before: &[&str]) -> Vec<String> {
    let mut out = vec![];
    for b in before {
        for part in src.split(b).skip(1) {
            if let Some(l) = part.trim_start().strip_prefix('"')
                && let Some(end) = l.find('"')
            {
                out.push(l[..end].to_string());
            }
        }
    }
    out
}

/// The literals that are match arms: `"key" =>`.
fn arms(src: &str) -> Vec<String> {
    src.lines()
        .filter_map(|l| {
            let l = l.trim_start().strip_prefix('"')?;
            let (key, rest) = l.split_once('"')?;
            rest.trim_start().starts_with("=>").then(|| key.to_string())
        })
        .collect()
}

#[test]
fn every_key_the_loaders_accept_has_a_field() {
    let app = |f: &str| {
        std::fs::read_to_string(format!(
            "{}/../synthesis-app/src/{f}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    };
    let mut keys: Vec<String> = vec![];
    let mut add = |prefix: &str, found: Vec<String>, at_least: usize| {
        assert!(found.len() >= at_least, "{prefix}: only {found:?} found");
        keys.extend(found.into_iter().map(|k| format!("{prefix}{k}")));
    };
    // orchestrator: the loader's own list; its two objects are listed by their keys
    let orch = synthesis_settings::ORCHESTRATOR_KEYS
        .iter()
        .filter(|k| !["version", "attempt", "planner"].contains(k))
        .map(|k| k.to_string())
        .collect();
    add("synt.orchestrator.", orch, 9);
    let settings = include_str!("../../synthesis-settings/src/lib.rs");
    let planner = body(settings, "match pk.as_str()", "\"attempt\" => match");
    add("synt.orchestrator.planner.", arms(planner), 4);
    let attempt = body(settings, "match ak.as_str()", "\"version\" => {}");
    add("synt.orchestrator.attempt.", arms(attempt), 2);
    let conductor = app("conductor/config.rs");
    add(
        "synt.conductor.",
        arms(body(&conductor, "match k.as_str()", "fn parse_confirm")),
        5,
    );
    let peers = include_str!("../../synthesis-peers/src/lib.rs");
    let read = body(peers, "pub fn from_settings", "pub fn with_repo");
    add(
        "synt.peers.",
        literals(read, &["flag(", "num(", "list(", ".get("]),
        20,
    );
    let notify = app("notify.rs");
    add(
        "synt.notify.",
        literals(body(&notify, "fn parse(n", "fn confined"), &[".get("]),
        5,
    );
    let login = app("login.rs");
    add(
        "synt.browser.",
        literals(
            body(&login, "pub fn parse_settings", "impl BrowserSettings"),
            &["raw.get("],
        ),
        8,
    );
    add("synt.browser.", vec!["screenshots".into()], 1);
    add(
        "synt.approvals.",
        vec!["one_tap".into(), "undo_seconds".into()],
        2,
    );
    let wt = app("wt.rs");
    add("synt.worktree.", literals(&wt, &["w.get("]), 2);
    let verify = app("verify_cfg.rs");
    add(
        "synt.verification.",
        arms(body(&verify, "match k.as_str()", "fn parse_checks")),
        3,
    );
    add(
        "synt.sandbox.limits.",
        synthesis_settings::SANDBOX_LIMIT_KEYS
            .map(String::from)
            .to_vec(),
        7,
    );
    keys.push("env".into());

    let schema = SettingsSchema::new();
    let missing: Vec<&String> = keys.iter().filter(|k| schema.field(k).is_none()).collect();
    assert!(missing.is_empty(), "no field for {missing:?}");
}
