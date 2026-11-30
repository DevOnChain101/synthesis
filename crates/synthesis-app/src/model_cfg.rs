//! The model choices of the USER `synt.json` for a settings UI: default and small model, output
//! limit, aliases, profiles and the fallback chain. Every edit is checked, then written atomically
//! through the loader's own validator; other keys stay. An error names the field and never repeats
//! a value that looks like a key.

use std::path::Path;

use serde_json::{Map, Value, json};
use synthesis_config::{SCHEMA_V1, load_state, looks_like_key, validate_versioned_config};

/// At most this many `fallback` entries (the schema's limit).
pub const MAX_FALLBACK: usize = 4;

/// What the user file holds now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Models {
    pub model: Option<String>,
    pub small_model: Option<String>,
    pub max_tokens: Option<u64>,
    /// `(alias, model)` in file order.
    pub aliases: Vec<(String, String)>,
    /// `(profile, candidate models)`.
    pub profiles: Vec<(String, Vec<String>)>,
    pub fallback: Vec<String>,
    pub reprobe_minutes: Option<u64>,
    /// The model chosen with `/model` (`state.json`): it wins over [`Self::model`].
    pub state_model: Option<String>,
}

/// One change. Text is as typed; empty text removes a single value.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Model(String),
    SmallModel(String),
    MaxTokens(String),
    Reprobe(String),
    /// Adds or replaces an alias.
    Alias(String, String),
    RemoveAlias(String),
    /// Adds or replaces a profile; the models separated by commas.
    Profile(String, String),
    RemoveProfile(String),
    AddFallback(String),
    RemoveFallback(usize),
    /// Moves the entry one place earlier.
    RaiseFallback(usize),
}

fn path_of(home: &Path) -> std::path::PathBuf {
    home.join("synt.json")
}

pub fn read(home: &Path) -> Result<Models, String> {
    let root = synthesis_settings::read_json(&path_of(home), "synt.json")?.unwrap_or(json!({}));
    let text = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(synthesis_harness::sanitize_for_display)
    };
    let map = |k: &str| root.get(k).and_then(Value::as_object);
    let candidates = |v: &Value| -> Vec<String> {
        v.as_array()
            .or_else(|| v.get("candidates").and_then(Value::as_array))
            .into_iter()
            .flatten()
            .filter_map(|c| text(Some(c)).or_else(|| text(c.get("model"))))
            .collect()
    };
    Ok(Models {
        model: text(root.get("model")),
        small_model: text(root.get("smallModel")),
        max_tokens: root.get("maxTokens").and_then(Value::as_u64),
        aliases: map("aliases")
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((synthesis_harness::sanitize_for_display(k), text(Some(v))?)))
            .collect(),
        profiles: map("profiles")
            .into_iter()
            .flatten()
            .map(|(k, v)| (synthesis_harness::sanitize_for_display(k), candidates(v)))
            .collect(),
        fallback: root
            .get("fallback")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| text(Some(v)))
            .collect(),
        reprobe_minutes: root.get("fallbackReprobeMinutes").and_then(Value::as_u64),
        state_model: load_state(home)
            .model
            .map(|m| synthesis_harness::sanitize_for_display(&m)),
    })
}

/// A model as typed: `provider/model`, a model id or an alias.
fn model(field: &str, raw: &str) -> Result<String, String> {
    let m = raw.trim();
    if m.is_empty() || m.len() > 200 || m.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "{field}: write a model as provider/model, without spaces"
        ));
    }
    // a key pasted into the wrong field is not written (the part after the provider is judged too)
    if looks_like_key(m) || m.split('/').any(looks_like_key) {
        return Err(format!("{field}: that looks like a key, not a model"));
    }
    Ok(m.to_string())
}

fn name(field: &str, raw: &str) -> Result<String, String> {
    let n = raw.trim();
    let ok = !n.is_empty()
        && n.len() <= 64
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok || looks_like_key(n) {
        return Err(format!("{field}: a name of 1-64 letters, digits, - _ ."));
    }
    Ok(n.to_string())
}

fn number(field: &str, raw: &str, max: u64) -> Result<Option<u64>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<u64>() {
        Ok(n) if (1..=max).contains(&n) => Ok(Some(n)),
        _ => Err(format!("{field}: a whole number from 1 to {max}")),
    }
}

type Change = Box<dyn FnMut(&mut Map<String, Value>) -> Result<(), String>>;

fn set(key: &'static str, value: Option<Value>) -> Change {
    Box::new(move |top| {
        match &value {
            Some(v) => {
                top.insert(key.into(), v.clone());
            }
            None => {
                top.shift_remove(key);
            }
        }
        Ok(())
    })
}

/// Changes one entry of the object at `key`; an emptied object is removed.
fn entry(key: &'static str, name: String, value: Option<Value>) -> Change {
    Box::new(move |top| {
        let map = top
            .entry(key)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| format!("{key}: it is not an object in synt.json"))?;
        match &value {
            Some(v) => {
                map.insert(name.clone(), v.clone());
            }
            None => {
                map.shift_remove(&name);
            }
        }
        if map.is_empty() {
            top.shift_remove(key);
        }
        Ok(())
    })
}

fn list(change: impl Fn(&mut Vec<Value>) -> Result<(), String> + 'static) -> Change {
    Box::new(move |top| {
        let mut l = match top.get("fallback") {
            None => vec![],
            Some(Value::Array(a)) => a.clone(),
            Some(_) => return Err("fallback: it is not a list in synt.json".into()),
        };
        change(&mut l)?;
        if l.is_empty() {
            top.shift_remove("fallback");
        } else {
            top.insert("fallback".into(), Value::Array(l));
        }
        Ok(())
    })
}

fn change(e: &Edit) -> Result<Change, String> {
    let optional = |field: &str, raw: &str| -> Result<Option<Value>, String> {
        if raw.trim().is_empty() {
            Ok(None)
        } else {
            model(field, raw).map(|m| Some(json!(m)))
        }
    };
    Ok(match e {
        Edit::Model(m) => set("model", optional("default model", m)?),
        Edit::SmallModel(m) => set("smallModel", optional("small model", m)?),
        Edit::MaxTokens(n) => set(
            "maxTokens",
            number("max output tokens", n, 10_000_000)?.map(|n| json!(n)),
        ),
        Edit::Reprobe(n) => set(
            "fallbackReprobeMinutes",
            number("minutes before the first model is tried again", n, 1440)?.map(|n| json!(n)),
        ),
        Edit::Alias(a, m) => entry(
            "aliases",
            name("alias", a)?,
            Some(json!(model("alias target", m)?)),
        ),
        Edit::RemoveAlias(a) => entry("aliases", a.clone(), None),
        Edit::Profile(p, models) => {
            let list = models
                .split(',')
                .filter(|m| !m.trim().is_empty())
                .map(|m| model("profile models", m))
                .collect::<Result<Vec<_>, _>>()?;
            if list.is_empty() || list.len() > 16 {
                return Err("profile models: 1 to 16 models, separated by commas".into());
            }
            entry(
                "profiles",
                name("profile", p)?,
                Some(json!({"candidates": list})),
            )
        }
        Edit::RemoveProfile(p) => entry("profiles", p.clone(), None),
        Edit::AddFallback(m) => {
            let m = model("fallback", m)?;
            if !m.contains('/') {
                return Err("fallback: write provider/model".into());
            }
            list(move |l| {
                if l.len() >= MAX_FALLBACK {
                    return Err(format!("fallback: at most {MAX_FALLBACK} models"));
                }
                if l.iter().any(|v| v.as_str() == Some(m.as_str())) {
                    return Err("fallback: that model is already listed".into());
                }
                l.push(json!(m));
                Ok(())
            })
        }
        &Edit::RemoveFallback(i) => list(move |l| {
            if i >= l.len() {
                return Err("fallback: the list changed; try again".into());
            }
            l.remove(i);
            Ok(())
        }),
        &Edit::RaiseFallback(i) => list(move |l| {
            if i == 0 || i >= l.len() {
                return Err("fallback: the list changed; try again".into());
            }
            l.swap(i - 1, i);
            Ok(())
        }),
    })
}

/// Applies `e` to the user `synt.json`. A file the loader would refuse is left as it is.
pub fn apply(home: &Path, e: &Edit) -> Result<(), String> {
    let mut change = change(e)?;
    synthesis_settings::edit_json_atomic(&path_of(home), "synt.json", |root| {
        let no = |m: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, m);
        let top = root
            .as_object_mut()
            .ok_or_else(|| no("synt.json is not an object".into()))?;
        if top.is_empty() {
            top.insert("$schema".into(), json!(SCHEMA_V1));
        }
        change(top).map_err(no)?;
        validate_versioned_config(root, "synt.json").map_err(|e| no(e.to_string()))
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthesis_config::{Env, LoadContext, load_config};

    #[test]
    fn edits_are_written_kept_beside_other_keys_and_read_by_a_new_session() {
        let t = tempfile::tempdir().unwrap();
        let h = std::fs::canonicalize(t.path()).unwrap();
        std::fs::write(
            h.join("synt.json"),
            json!({"$schema": SCHEMA_V1, "claude": {"readUserConfig": false},
                "profiles": {"old": [{"model": "a/b"}]}})
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            read(&h).unwrap().profiles,
            [("old".into(), vec!["a/b".into()])]
        );
        for e in [
            Edit::Model("acme/big".into()),
            Edit::SmallModel("acme/small".into()),
            Edit::MaxTokens("9000".into()),
            Edit::Reprobe("7".into()),
            Edit::Alias("opus".into(), "acme/big".into()),
            Edit::Profile("fast".into(), "acme/small, acme/big".into()),
            Edit::RemoveProfile("old".into()),
            Edit::AddFallback("acme/small".into()),
            Edit::AddFallback("openai/gpt-x".into()),
            Edit::RaiseFallback(1),
        ] {
            apply(&h, &e).unwrap_or_else(|why| panic!("{e:?}: {why}"));
        }
        let m = read(&h).unwrap();
        assert_eq!(m.fallback, ["openai/gpt-x", "acme/small"]);
        assert_eq!(m.profiles.len(), 1);
        let env = Env::default();
        let c = load_config(&LoadContext {
            cwd: &h.join("ws"),
            synthesis_home: &h,
            user_home: &h,
            env: &env,
        })
        .unwrap();
        assert_eq!(c.model.as_deref(), Some("acme/big"));
        assert_eq!(c.small_model.as_deref(), Some("acme/small"));
        assert_eq!(c.max_tokens, 9000.0);
        assert_eq!(c.aliases["opus"].as_deref(), Some("acme/big"));
        assert_eq!(c.extra["fallbackReprobeMinutes"], 7);
        assert_eq!(c.extra["claude"], json!({"readUserConfig": false}));
        // emptied values leave no key behind
        for e in [
            Edit::Model(String::new()),
            Edit::RemoveAlias("opus".into()),
            Edit::RemoveFallback(0),
            Edit::RemoveFallback(0),
        ] {
            apply(&h, &e).unwrap();
        }
        let text = std::fs::read_to_string(h.join("synt.json")).unwrap();
        let file: Value = serde_json::from_str(&text).unwrap();
        for gone in ["model", "aliases", "fallback"] {
            assert!(file.get(gone).is_none(), "{gone}: {text}");
        }
        assert_eq!(file["smallModel"], "acme/small");
    }

    #[test]
    fn a_refused_value_names_the_field_repeats_no_key_and_writes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let h = t.path();
        const KEY: &str = "sk-ant-api03-abcdefghijklmnop";
        for (e, field) in [
            (Edit::Model(KEY.into()), "default model"),
            (Edit::SmallModel(format!("acme/{KEY}")), "small model"),
            (Edit::SmallModel("two words".into()), "small model"),
            (Edit::MaxTokens("0".into()), "max output tokens"),
            (Edit::Reprobe("1441".into()), "minutes"),
            (Edit::Alias("a b".into(), "x/y".into()), "alias"),
            (Edit::Profile("p".into(), " , ".into()), "profile models"),
            (Edit::AddFallback("noslash".into()), "fallback"),
            (Edit::RemoveFallback(0), "fallback"),
        ] {
            let why = apply(h, &e).unwrap_err();
            assert!(why.contains(field) && !why.contains("abcdefgh"), "{why}");
        }
        assert!(!h.join("synt.json").exists());
        for i in 0..MAX_FALLBACK {
            apply(h, &Edit::AddFallback(format!("a/m{i}"))).unwrap();
        }
        assert!(apply(h, &Edit::AddFallback("a/more".into())).is_err());
        // a file the loader refuses is not touched
        let bad = json!({"$schema": SCHEMA_V1, "nonsense": 1}).to_string();
        std::fs::write(h.join("synt.json"), &bad).unwrap();
        assert!(apply(h, &Edit::Model("a/b".into())).is_err());
        assert_eq!(std::fs::read_to_string(h.join("synt.json")).unwrap(), bad);
    }
}
