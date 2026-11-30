//! Every saved API key is masked in a session, not only the one the session sends: a command can
//! print any of them (ADR-011 amendment 1). Values read here are for the redactor only and never
//! go into a request.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::SystemTime;

use synthesis_config::secrets::{Entry, Secrets};
use synthesis_config::{Config, saved_ref};
use synthesis_events::Redactor;
use synthesis_harness::sanitize_for_display as san;

/// Shortest value masked by value (the length the other secrets of a session need).
const MIN: usize = 8;

/// The saved keys of one synt home as a running session knows them.
pub struct Watch {
    secrets: Secrets,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    stamp: Option<(SystemTime, u64)>,
    /// The index rows whose value was read: a changed row is read again, the others are not (the
    /// system may ask the person for each read).
    read: BTreeMap<String, Entry>,
}

/// What a look found: the values, and one line per key that is not masked by value.
#[derive(Default)]
pub struct Found {
    pub values: Vec<String>,
    pub unmasked: Vec<String>,
}

impl Watch {
    /// Reads every key the index lists, and reports those `user` refers to that cannot be read.
    /// `user` is the person's own config. Blocking (the OS store may prompt).
    pub fn open(secrets: Secrets, user: &Config) -> (Self, Found) {
        let watch = Self {
            secrets,
            seen: Mutex::default(),
        };
        let mut found = watch.look(None);
        let known = watch.secrets.entries().unwrap_or_default();
        for p in user.providers.values() {
            let headers = p.saved_headers.iter().flat_map(|h| h.values());
            for name in saved_ref(p)
                .map(|(_, n)| n)
                .into_iter()
                .chain(headers.map(String::as_str))
            {
                if !known.contains_key(name) {
                    found.unmasked.push(format!("{}: not saved", san(name)));
                }
            }
        }
        (watch, found)
    }

    /// The keys saved since the last look. Cheap when nothing changed (one `stat`). `r` learns
    /// them before the lock is released: a parallel caller that finds nothing new may mask at once.
    fn look(&self, r: Option<&Redactor>) -> Found {
        let mut found = Found::default();
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = self.secrets.changed_stamp();
        if stamp.is_none() || stamp == seen.stamp {
            return found;
        }
        seen.stamp = stamp;
        let entries = match self.secrets.entries() {
            Ok(e) => e,
            Err(e) => {
                found.unmasked.push(san(&e));
                return found;
            }
        };
        for (name, entry) in entries {
            if seen.read.get(&name) == Some(&entry) {
                continue;
            }
            match self.secrets.reveal(&name) {
                Ok(v) if v.expose().len() >= MIN => {
                    for value in forms(v.expose()) {
                        if r.is_some_and(|r| r.add_secret_min(value, MIN).is_err()) {
                            found
                                .unmasked
                                .push(format!("{}: could not be registered", san(&name)));
                        }
                        found.values.push(value.to_string());
                    }
                    seen.read.insert(name, entry);
                }
                Ok(_) => found
                    .unmasked
                    .push(format!("{}: shorter than {MIN} characters", san(&name))),
                Err(e) => found.unmasked.push(format!("{}: {}", san(&name), san(&e))),
            }
        }
        found
    }

    /// Registers what was saved since the last look.
    pub fn learn(&self, r: &Redactor) {
        warn(&self.look(Some(r)).unmasked);
    }
}

/// The value, and the token alone of a saved `<scheme> <token>` header (`Bearer`, `Basic`,
/// `Token`, any other): output may show either.
pub(crate) fn forms(v: &str) -> impl Iterator<Item = &str> {
    let token = v
        .split_once(' ')
        .map(|(scheme, t)| (scheme, t.trim()))
        .filter(|(scheme, t)| {
            scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && !t.contains(char::is_whitespace)
                && t.len() >= MIN
        })
        .map(|(_, t)| t);
    std::iter::once(v).chain(token)
}

/// Says which keys are only covered by the built-in patterns.
pub fn warn(unmasked: &[String]) {
    for line in unmasked {
        eprintln!(
            "synt: warning: saved key not masked by value ({line}); only the built-in secret patterns apply to it"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use synthesis_config::secrets::{Binding, SecretText};
    use synthesis_harness::EventSink;

    const ONE: &str = "fake-inactive-key-one-000000";
    const TWO: &str = "fake-added-later-key-two-000";

    #[test]
    fn every_saved_key_is_masked_also_one_saved_while_the_session_runs() {
        let d = tempfile::tempdir().unwrap();
        let secrets = Secrets::with_store(d.path(), Err("test".into()));
        let save = |id: &str, v: &str| {
            let bind = Binding::provider(id, "https://x.example/", "openai");
            secrets
                .set(
                    &format!("provider/{id}/apiKey"),
                    &SecretText::new(v),
                    &bind,
                    true,
                )
                .unwrap();
        };
        save("one", ONE);
        let mut user = Config::default();
        user.providers.get_mut("openai").unwrap().api_key_source =
            Some("{secret:provider/openai/apiKey}".into());
        let (watch, found) = Watch::open(secrets.clone(), &user);
        assert_eq!(found.values, [ONE]);
        // referred to but not there: said, by name only
        assert_eq!(found.unmasked.len(), 1);
        assert!(found.unmasked[0].contains("provider/openai/apiKey"));
        let sink = EventSink::new(std::io::sink(), "s", found.values);
        sink.on_learn(Arc::new(move |r| watch.learn(r)));
        assert_eq!(sink.redact(TWO), TWO);
        save("two", TWO);
        let seen = sink.redact(&format!("{ONE} {TWO}"));
        assert_eq!(seen, "[REDACTED:secret] [REDACTED:secret]");
    }

    #[test]
    fn a_saved_header_value_is_masked_and_a_missing_one_is_named() {
        use synthesis_config::secrets::{header_name, reference};
        const VALUE: &str = "fake-saved-header-value-0000";
        let d = tempfile::tempdir().unwrap();
        let secrets = Secrets::with_store(d.path(), Err("test".into()));
        let name = header_name("gw", "X-Gate");
        let bind = Binding::provider("gw", "https://x.example/", "openai");
        secrets
            .set(&name, &SecretText::new(VALUE), &bind, true)
            .unwrap();
        std::fs::write(
            d.path().join("synt.json"),
            serde_json::json!({"$schema": "config.json/v1", "providers": {"gw": {"headers": {
                "X-Gate": reference(&name), "X-Gone": reference(&header_name("gw", "X-Gone"))}}}})
            .to_string(),
        )
        .unwrap();
        let env = synthesis_config::Env::default();
        let user = synthesis_config::load_config(&synthesis_config::LoadContext {
            cwd: &d.path().join("ws"),
            synthesis_home: d.path(),
            user_home: d.path(),
            env: &env,
        })
        .unwrap();
        let (_, found) = Watch::open(secrets, &user);
        assert_eq!(found.values, [VALUE]);
        assert_eq!(found.unmasked.len(), 1);
        assert!(found.unmasked[0].contains("X-Gone"));
    }
}
