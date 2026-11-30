//! "Save into secure storage" (docs/specs/settings-ui.md 3.8): a key the person already has in an
//! environment variable, a file or the legacy `auth.json` is copied into the saved keys, bound to
//! the provider's current address, and `synt.json` then refers to it. A variable's or a file's
//! content is read only on that click (the plan before it checks that it is there; `auth.json` is
//! parsed to find the provider's entry). The source is never changed or removed. Not reachable
//! over any protocol.

use std::path::PathBuf;

use sha2::{Digest, Sha256};
use synthesis_config::{CredentialKind, SubstCtx, file_credential, substitute_string};

use super::*;

/// What the person is shown before the copy.
#[derive(Clone, Debug, PartialEq)]
pub struct Import {
    /// `{env:NAME}`, `{file:path}` or `auth.json`.
    pub from: String,
    pub text: String,
    /// Changes with the source, the file it resolves to, the address and the protocol.
    pub hash: String,
}

enum Source {
    Ref(Ref),
    AuthJson(SecretText, CredentialKind),
}

struct Planned {
    shown: Import,
    source: Source,
    bind: Binding,
    edit: Editor,
}

/// `None`: the provider has nothing to import (a saved key, no key wanted, or no source). `Err`:
/// there is a source and why it cannot be imported.
pub fn import_plan(ctx: &Ctx<'_>, id: &str) -> Option<Result<Import, String>> {
    plan(ctx, id).map(|r| r.map(|p| p.shown))
}

/// Copies the key into the saved keys and points `providers.<id>` at it. `approved` is the
/// [`Import::hash`] the person accepted; `allow_file` as for [`Secrets::set`].
pub fn import_key(
    ctx: &Ctx<'_>,
    secrets: &Secrets,
    id: &str,
    approved: &str,
    allow_file: bool,
) -> Result<Backend, SetError> {
    let failed = SetError::Failed;
    let mut p = plan(ctx, id)
        .ok_or_else(|| failed("there is nothing to import".into()))?
        .map_err(failed)?;
    if p.shown.hash != approved {
        return Err(failed(
            "the source or the address changed since it was shown; nothing was saved".into(),
        ));
    }
    // the file edit is tried first: a refused one stores nothing
    let mut root = read(ctx.home).map_err(failed)?;
    (p.edit)(&mut root).map_err(|e| failed(e.to_string()))?;
    let value = match p.source {
        Source::AuthJson(v, _) => v,
        Source::Ref(Ref::File(_, real)) => read_planned(&real, ctx).map_err(failed)?,
        Source::Ref(r) => substituted(&r.render(), ctx).map_err(failed)?,
    };
    let name = api_key_name(id);
    let backend = secrets.set(&name, &value, &p.bind, allow_file)?;
    synthesis_settings::edit_json_atomic(&path_of(ctx.home), "synt.json", p.edit).map_err(|e| {
        failed(format!(
            "the key was saved, but synt.json was not changed: {e}"
        ))
    })?;
    Ok(backend)
}

fn plan(ctx: &Ctx<'_>, id: &str) -> Option<Result<Planned, String>> {
    let root = read(ctx.home).ok()?;
    let entry = group_of(&root, id).and_then(|g| root[g].get(id));
    let builtin = BUILTIN_IDS.contains(&id);
    if entry.is_none() && !builtin {
        return None;
    }
    let none = json!({});
    let e = entry.unwrap_or(&none);
    if e.get("noAuth") == Some(&json!(true)) {
        return None;
    }
    let source = match eff(e, "apiKey") {
        Some(Value::String(s)) if s.starts_with("{env:") || s.starts_with("{file:") => {
            source_ref(s, builtin, ctx).map(Source::Ref)
        }
        // a saved key, a key written in the file (moving it would remove the source) or none wanted
        Some(_) => return None,
        None if eff(e, "authToken").is_some() => return None,
        None => {
            let c = file_credential(id, ctx.home)?;
            Ok(Source::AuthJson(SecretText::new(c.secret), c.kind))
        }
    };
    Some(source.and_then(|source| finish(ctx, id, e, builtin, source)))
}

const OTHER_PRODUCTS: [&str; 4] = ["ANTHROPIC_", "OPENAI_", "CLAUDE_", "CODEX_"];

/// The content of the file the plan named (`real`, resolved), under the loader's checks. A path
/// that now resolves elsewhere, before or after the read, is refused.
fn read_planned(real: &str, ctx: &Ctx<'_>) -> Result<SecretText, String> {
    let same = || std::fs::canonicalize(real).is_ok_and(|now| now.to_string_lossy() == real);
    let changed = || "the file changed since it was shown; nothing was saved".to_string();
    if !same() {
        return Err(changed());
    }
    let got = substituted(&format!("{{file:{real}}}"), ctx)?;
    if !same() {
        return Err(changed());
    }
    Ok(got)
}

fn substituted(reference: &str, ctx: &Ctx<'_>) -> Result<SecretText, String> {
    let got = substitute_string(
        reference,
        &SubstCtx {
            env: ctx.env,
            base_dir: ctx.home,
            user_home: ctx.user_home,
            allow_file: true,
        },
    );
    got.value
        .map(SecretText::new)
        .ok_or_else(|| got.warning.unwrap_or_else(|| "the source is empty".into()))
}

/// The reference of the entry, held to the rules of the form. The vendor's own variables may feed
/// the vendor's own provider.
fn source_ref(s: &str, builtin: bool, ctx: &Ctx<'_>) -> Result<Ref, String> {
    let env = s.strip_prefix("{env:").and_then(|r| r.strip_suffix('}'));
    let r = match env {
        Some(n) if builtin && env_name_shape(n) && env_vendor(n) => Ref::Env(n.into()),
        _ => parse_ref(s, ctx)?,
    };
    match &r {
        // another product's variable is never taken over (ADR-011: only SYNT_* and one's own)
        Ref::Env(n) if OTHER_PRODUCTS.iter().any(|p| n.starts_with(p)) => Err(format!(
            "{{env:{n}}} belongs to another product and is not imported; paste a key made for Synthesis instead"
        )),
        Ref::Env(n) if ctx.env.get_nonempty(n).is_none() => Err(format!(
            "{{env:{n}}} is not set in the app's environment; paste the key instead"
        )),
        Ref::File(p, real) if !PathBuf::from(real).is_file() => Err(format!(
            "{{file:{}}} cannot be read; paste the key instead",
            san(p)
        )),
        _ => Ok(r),
    }
}

fn finish(
    ctx: &Ctx<'_>,
    id: &str,
    e: &Value,
    builtin: bool,
    source: Source,
) -> Result<Planned, String> {
    if eff(e, "authToken").is_some() {
        return Err(
            "this provider has an authToken in synt.json (it wins over the key); remove it there first"
                .into(),
        );
    }
    let protocol = protocol_of(id, e);
    let url = eff(e, "baseURL").and_then(Value::as_str);
    if !builtin {
        if url.is_none() {
            return Err("this provider has no base URL in synt.json; set one first".into());
        }
        // a saved key never switches protocol by its prefix, as an unsaved one may
        if e.get("type").is_none() && e.get("npm").is_none() {
            return Err("choose the protocol first: Edit this provider and save it".into());
        }
    }
    let target = ctx.env.get_nonempty("SYNT_PROVIDER").unwrap_or("anthropic");
    if ctx.env.get_nonempty("SYNT_BASE_URL").is_some() && target.eq_ignore_ascii_case(id) {
        return Err(
            "SYNT_BASE_URL overrides this provider's address, so a saved key would not be used"
                .into(),
        );
    }
    let bind = binding_of(id, protocol, url.unwrap_or_default())?;
    let from = match &source {
        Source::Ref(r) => r.render(),
        Source::AuthJson(..) => "auth.json".into(),
    };
    let what = match &source {
        Source::Ref(r) => r.shown(),
        Source::AuthJson(..) => format!("the entry of {} in auth.json", san(id)),
    };
    // an auth.json token is sent as a Bearer token: the saved key keeps that
    let bearer = matches!(source, Source::AuthJson(_, CredentialKind::Token));
    let owned = id.to_string();
    let mut edit: Editor = if builtin {
        let draft = Draft {
            id: owned.clone(),
            api_key: reference(&api_key_name(id)),
            ..Default::default()
        };
        builtin_editor(owned.clone(), &draft)?
    } else {
        let key = reference(&api_key_name(id));
        let owned = owned.clone();
        Box::new(move |root: &mut Value| {
            let no = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_string());
            let g = group_of(root, &owned).ok_or_else(|| no("the provider is gone"))?;
            let entry = root[g][&owned]
                .as_object_mut()
                .ok_or_else(|| no("the entry is not an object"))?;
            if let Some(Value::Object(o)) = entry.get_mut("options") {
                o.shift_remove("apiKey");
            }
            entry.insert("apiKey".into(), json!(key));
            validate_versioned_config(root, "synt.json").map_err(|e| no(&e.to_string()))
        })
    };
    if bearer {
        let mut inner = edit;
        edit = Box::new(move |root: &mut Value| {
            inner(root)?;
            if let Some(g) = group_of(root, &owned) {
                root[g][&owned]["authHeader"] = json!("bearer");
            }
            Ok(())
        });
    }
    let dest = host_of(&bind.base_url);
    let text = format!(
        "Copies {} into secure storage. The key is then sent only to {} ({} protocol), and synt.json refers to the saved key. The source is not changed or deleted: remove it yourself once the provider works.",
        san(&what),
        san(&dest),
        bind.protocol
    );
    let hash = Sha256::digest(format!("{what}|{}|{}", bind.base_url, bind.protocol).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Planned {
        shown: Import { from, text, hash },
        source,
        bind,
        edit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthesis_config::Env;

    const KEY: &str = "fake-imported-key-0123456789WXYZ";

    fn setup(env: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf, Env) {
        let t = tempfile::tempdir().unwrap();
        let r = std::fs::canonicalize(t.path()).unwrap();
        let (h, u) = (r.join("home"), r.join("user"));
        std::fs::create_dir_all(&h).unwrap();
        std::fs::create_dir_all(&u).unwrap();
        let env = Env::from_pairs(env.iter().map(|(k, v)| (*k, v.to_string())));
        (t, h, u, env)
    }

    fn write(h: &std::path::Path, name: &str, v: Value) {
        std::fs::write(h.join(name), v.to_string()).unwrap();
    }

    fn file(h: &std::path::Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(h.join("synt.json")).unwrap()).unwrap()
    }

    fn mem(h: &std::path::Path) -> Secrets {
        Secrets::with_store(h, Ok(keyring_core::mock::Store::new().unwrap()))
    }

    #[test]
    fn an_env_key_moves_to_the_store_bound_to_its_address_and_the_source_stays() {
        let (_t, h, u, env) = setup(&[("MY_KEY", KEY)]);
        write(
            &h,
            "synt.json",
            json!({"$schema": SCHEMA_V1, "providers": {"acme": {"type": "openai",
                "baseURL": "https://llm.example.com/v1", "apiKey": "{env:MY_KEY}"}}}),
        );
        let c = Ctx {
            home: &h,
            user_home: &u,
            env: &env,
        };
        let s = mem(&h);
        let plan = import_plan(&c, "acme").unwrap().unwrap();
        assert!(
            plan.text.contains("{env:MY_KEY}") && plan.text.contains("https://llm.example.com")
        );
        assert!(!plan.text.contains(KEY) && !plan.hash.contains(KEY));
        assert!(import_key(&c, &s, "acme", "stale", false).is_err());
        assert!(s.entries().unwrap().is_empty());
        import_key(&c, &s, "acme", &plan.hash, false).unwrap();
        assert_eq!(
            file(&h)["providers"]["acme"]["apiKey"],
            "{secret:provider/acme/apiKey}"
        );
        assert!(!file(&h).to_string().contains(KEY));
        let bind = Binding::provider("acme", "https://llm.example.com/v1", "openai");
        assert_eq!(
            s.read("provider/acme/apiKey", &bind).unwrap().0.expose(),
            KEY
        );
        assert_eq!(env.get("MY_KEY"), Some(KEY));
        assert!(import_plan(&c, "acme").is_none());
    }

    #[test]
    fn refused_sources_and_refused_entries_store_nothing() {
        let (_t, h, u, env) = setup(&[("AWS_SECRET_ACCESS_KEY", KEY), ("MY_KEY", KEY)]);
        std::fs::create_dir_all(u.join(".ssh")).unwrap();
        std::fs::write(u.join(".ssh/id_ed25519"), KEY).unwrap();
        let p =
            |key: &str| json!({"type": "openai", "baseURL": "https://x.example/v1", "apiKey": key});
        write(
            &h,
            "synt.json",
            json!({"$schema": SCHEMA_V1, "providers": {
                "cloud": p("{env:AWS_SECRET_ACCESS_KEY}"),
                "ssh": p("{file:~/.ssh/id_ed25519}"),
                "unset": p("{env:NOT_SET_HERE}"),
                "vendor": p("{env:SYNT_API_KEY}"),
                "notype": {"baseURL": "https://x.example/v1", "apiKey": "{env:MY_KEY}"},
                "plain": {"type": "openai", "baseURL": "http://remote.example/v1", "apiKey": "{env:MY_KEY}"},
                "literal": p("abc")}}),
        );
        let c = Ctx {
            home: &h,
            user_home: &u,
            env: &env,
        };
        let s = mem(&h);
        for id in ["cloud", "ssh", "unset", "vendor", "notype", "plain"] {
            let e = import_plan(&c, id).unwrap().unwrap_err();
            assert!(!e.contains(KEY), "{id}: {e}");
            assert!(import_key(&c, &s, id, "x", true).is_err(), "{id}");
        }
        assert!(import_plan(&c, "literal").is_none());
        assert!(import_plan(&c, "absent").is_none());
        assert!(s.entries().unwrap().is_empty());
    }

    #[test]
    fn a_file_key_and_an_auth_json_token_import_and_stay_where_they_were() {
        let (_t, h, u, env) = setup(&[]);
        std::fs::create_dir_all(h.join("keys")).unwrap();
        std::fs::write(h.join("keys/acme"), format!("{KEY}\n")).unwrap();
        let auth = json!({"anthropic": {"type": "token", "token": KEY}});
        write(&h, "auth.json", auth.clone());
        write(
            &h,
            "synt.json",
            json!({"$schema": SCHEMA_V1, "providers": {"acme": {"type": "anthropic",
                "baseURL": "https://llm.example.com", "apiKey": "{file:./keys/acme}"}}}),
        );
        let c = Ctx {
            home: &h,
            user_home: &u,
            env: &env,
        };
        let s = mem(&h);
        for id in ["acme", "anthropic"] {
            let plan = import_plan(&c, id).unwrap().unwrap();
            import_key(&c, &s, id, &plan.hash, false).unwrap();
            assert_eq!(s.reveal(&api_key_name(id)).unwrap().expose(), KEY, "{id}");
        }
        let f = file(&h);
        assert_eq!(f["providers"]["anthropic"]["authHeader"], "bearer");
        assert!(f["providers"]["acme"].get("authHeader").is_none());
        assert!(h.join("keys/acme").exists());
        assert_eq!(
            std::fs::read_to_string(h.join("auth.json")).unwrap(),
            auth.to_string()
        );
    }

    #[test]
    fn without_a_secure_store_nothing_is_saved_until_the_person_agrees() {
        let (_t, h, u, env) = setup(&[("SYNT_GW", KEY)]);
        write(
            &h,
            "synt.json",
            json!({"$schema": SCHEMA_V1, "providers": {"gw": {"type": "openai",
                "baseURL": "https://x.example/v1", "apiKey": "{env:SYNT_GW}"}}}),
        );
        let c = Ctx {
            home: &h,
            user_home: &u,
            env: &env,
        };
        let s = Secrets::with_store(&h, Err("none".into()));
        let hash = import_plan(&c, "gw").unwrap().unwrap().hash;
        assert!(matches!(
            import_key(&c, &s, "gw", &hash, false),
            Err(SetError::NoSecureStore(_))
        ));
        assert_eq!(file(&h)["providers"]["gw"]["apiKey"], "{env:SYNT_GW}");
        assert_eq!(import_key(&c, &s, "gw", &hash, true), Ok(Backend::File));
    }

    #[test]
    fn another_products_variable_is_not_imported() {
        let names = [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "CLAUDE_CODE_KEY",
            "CODEX_API_KEY",
        ];
        let (_t, h, u, env) = setup(&names.map(|n| (n, KEY)));
        let c = Ctx {
            home: &h,
            user_home: &u,
            env: &env,
        };
        let s = mem(&h);
        for n in names {
            write(
                &h,
                "synt.json",
                json!({"$schema": SCHEMA_V1, "providers": {"acme": {"type": "openai",
                    "baseURL": "https://x.example/v1", "apiKey": format!("{{env:{n}}}")}}}),
            );
            let e = import_plan(&c, "acme").unwrap().unwrap_err();
            assert!(
                e.contains("another product") && !e.contains(KEY),
                "{n}: {e}"
            );
            assert!(import_key(&c, &s, "acme", "x", true).is_err());
        }
        assert!(s.entries().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_read_refuses_a_planned_file_that_became_a_link() {
        let (_t, h, u, env) = setup(&[]);
        std::fs::create_dir_all(h.join("keys")).unwrap();
        let (planned, other) = (h.join("keys/acme"), h.join("keys/other"));
        std::fs::write(&planned, KEY).unwrap();
        std::fs::write(&other, "fake-other-content-000000").unwrap();
        let c = Ctx {
            home: &h,
            user_home: &u,
            env: &env,
        };
        let real = planned.to_string_lossy().into_owned();
        assert_eq!(read_planned(&real, &c).unwrap().expose(), KEY);
        std::fs::remove_file(&planned).unwrap();
        std::os::unix::fs::symlink(&other, &planned).unwrap();
        assert!(read_planned(&real, &c).unwrap_err().contains("changed"));
    }
}
