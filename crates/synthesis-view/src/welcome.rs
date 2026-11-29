//! The Super Agent welcome page's usage card: tokens, messages and models of the sessions saved on this machine,
//! read once from `synt.db` off the UI thread and then filtered in memory (workspace, range). Nothing is
//! estimated: a figure the events do not carry is `None`. No money.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde_json::Value;
use synthesis_session::{Reader, UsageEvent};

use crate::workspaces::fold_dir;

const SEC_DAY: i64 = 86_400;
/// Weeks of the activity heatmap (the current week included).
pub const HEAT_WEEKS: usize = 26;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub prompts: u64,
    pub replies: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Tokens of sub-agent replies (part of the four above).
    pub sub_tokens: u64,
    /// Some reply reported a cache read or write.
    pub cache_seen: bool,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.prompts = self.prompts.saturating_add(o.prompts);
        self.replies = self.replies.saturating_add(o.replies);
        self.input = self.input.saturating_add(o.input);
        self.output = self.output.saturating_add(o.output);
        self.cache_read = self.cache_read.saturating_add(o.cache_read);
        self.cache_write = self.cache_write.saturating_add(o.cache_write);
        self.sub_tokens = self.sub_tokens.saturating_add(o.sub_tokens);
        self.cache_seen |= o.cache_seen;
    }

    pub fn tokens(&self) -> u64 {
        [self.output, self.cache_read, self.cache_write]
            .iter()
            .fold(self.input, |a, b| a.saturating_add(*b))
    }

    pub fn messages(&self) -> u64 {
        self.prompts.saturating_add(self.replies)
    }

    /// Cached share of the prompt tokens (the TUI's Context metric); `None`: no cache use was ever reported.
    pub fn cache_hit(&self) -> Option<f64> {
        let prompt = self.tokens().saturating_sub(self.output);
        (self.cache_seen && prompt > 0).then(|| self.cache_read as f64 / prompt as f64)
    }
}

/// One session's day with one model (`model` is `None` for the person's own messages).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Bucket {
    session: u32,
    workspace: u32,
    day: i64,
    model: Option<u32>,
    c: Counts,
}

/// Memory grows with sessions x days x models, never with the number of events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageData {
    /// Workspace roots as stored, one per folder.
    pub workspaces: Vec<String>,
    models: Vec<String>,
    buckets: Vec<Bucket>,
    /// Minutes east of UTC the days were taken in.
    pub tz_min: i32,
}

/// Folds the events (ordered by session, then sequence) into [`UsageData`].
#[derive(Default)]
pub struct Builder {
    data: UsageData,
    session: String,
    sessions: u32,
    folders: HashMap<String, u32>,
    roots: HashMap<String, u32>,
    models: HashMap<String, u32>,
    /// The model of each agent's open turn (`None` key: the main agent).
    open: HashMap<Option<String>, u32>,
    buckets: HashMap<(u32, i64, Option<u32>), usize>,
}

impl Builder {
    pub fn new(tz_min: i32) -> Self {
        let mut b = Self::default();
        b.data.tz_min = tz_min;
        b
    }

    fn model(&mut self, label: String) -> u32 {
        let next = self.data.models.len() as u32;
        *self.models.entry(label).or_insert_with_key(|k| {
            self.data.models.push(k.clone());
            next
        })
    }

    fn workspace(&mut self, root: &str) -> u32 {
        // the raw root is looked up first: `fold_dir` touches the file system
        if let Some(i) = self.roots.get(root) {
            return *i;
        }
        let next = self.data.workspaces.len() as u32;
        let i = *self.folders.entry(fold_dir(root)).or_insert_with(|| {
            self.data.workspaces.push(root.to_string());
            next
        });
        self.roots.insert(root.to_string(), i);
        i
    }

    /// A row that cannot be read (no timestamp, broken payload) is skipped or counts as zero, never fails.
    pub fn push(&mut self, e: &UsageEvent<'_>) {
        if e.session != self.session {
            self.session = e.session.to_string();
            self.sessions += 1;
            self.open.clear();
        }
        let payload: Value = e
            .payload
            .and_then(|p| serde_json::from_str(p).ok())
            .unwrap_or(Value::Null);
        let agent = e.agent.map(String::from);
        let mut c = Counts::default();
        let mut model = None;
        match e.kind {
            "turn.started" => {
                let m = payload["model"].as_str().unwrap_or_default();
                if !m.is_empty() {
                    // shortcut: a failover reply counts for the model that was asked; follow
                    // `model.failover` if that ever matters
                    let label = match payload["provider"].as_str() {
                        Some(p) if !p.is_empty() && !m.starts_with(&format!("{p}/")) => {
                            format!("{p}/{m}")
                        }
                        _ => m.to_string(),
                    };
                    let i = self.model(label);
                    self.open.insert(agent, i);
                }
                return;
            }
            "user.message" => c.prompts = 1,
            "turn.completed" => {
                model = Some(match self.open.remove(&agent) {
                    Some(i) => i,
                    None => self.model("unknown".into()),
                });
                let n = |k: &str| payload["usage"][k].as_u64();
                c.replies = 1;
                c.input = n("input_tokens").unwrap_or(0);
                c.output = n("output_tokens").unwrap_or(0);
                c.cache_read = n("cache_read_input_tokens").unwrap_or(0);
                c.cache_write = n("cache_creation_input_tokens").unwrap_or(0);
                c.cache_seen = n("cache_read_input_tokens").is_some()
                    || n("cache_creation_input_tokens").is_some();
                if e.agent.is_some() {
                    c.sub_tokens = c.tokens();
                }
            }
            _ => return,
        }
        let Some(ts) = e.ts_s else { return };
        let day = ts
            .saturating_add(i64::from(self.data.tz_min) * 60)
            .div_euclid(SEC_DAY);
        let workspace = self.workspace(e.workspace);
        let session = self.sessions;
        let at = *self
            .buckets
            .entry((session, day, model))
            .or_insert_with(|| {
                self.data.buckets.push(Bucket {
                    session,
                    workspace,
                    day,
                    model,
                    c: Counts::default(),
                });
                self.data.buckets.len() - 1
            });
        self.data.buckets[at].c.add(&c);
    }

    pub fn finish(self) -> UsageData {
        self.data
    }
}

/// Blocking (read-only SQLite): a background thread only. A home without a database is an empty history;
/// `Err`: the database cannot be read (locked, damaged, a layout this build does not know).
pub fn load(home: &Path, tz_min: i32) -> Result<UsageData, String> {
    let mut b = Builder::new(tz_min);
    if home.join("synt.db").exists() {
        Reader::open(home)
            .and_then(|r| r.for_each_usage_event(|e| b.push(&e)))
            .map_err(|e| e.to_string())?;
    }
    Ok(b.finish())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Range {
    #[default]
    All,
    Days30,
    Days7,
}

impl Range {
    pub const EVERY: [Range; 3] = [Range::All, Range::Days30, Range::Days7];

    pub fn label(self) -> &'static str {
        match self {
            Range::All => "All",
            Range::Days30 => "30 days",
            Range::Days7 => "7 days",
        }
    }

    /// The calendar days counted, today included.
    fn holds(self, day: i64, today: i64) -> bool {
        let n = match self {
            Range::All => return true,
            Range::Days30 => 30,
            Range::Days7 => 7,
        };
        day <= today && day > today - n
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelStat {
    pub name: String,
    pub c: Counts,
    /// Of all tokens in the selection, 0..1.
    pub share: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub sessions: u64,
    pub active_days: u64,
    pub total: Counts,
    /// Most tokens first.
    pub models: Vec<ModelStat>,
    /// The model with the most replies (tokens break a tie).
    pub favourite: Option<String>,
}

impl UsageData {
    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    fn in_workspace(&self, ws: Option<usize>) -> impl Iterator<Item = &Bucket> {
        self.buckets
            .iter()
            .filter(move |b| ws.is_none_or(|w| b.workspace as usize == w))
    }

    pub fn today(&self, now_ms: i64) -> i64 {
        (now_ms.div_euclid(1000) + i64::from(self.tz_min) * 60).div_euclid(SEC_DAY)
    }

    pub fn summary(&self, ws: Option<usize>, range: Range, today: i64) -> Summary {
        let mut s = Summary::default();
        let (mut sessions, mut days) = (BTreeSet::new(), BTreeSet::new());
        let mut models: BTreeMap<u32, Counts> = BTreeMap::new();
        for b in self.in_workspace(ws).filter(|b| range.holds(b.day, today)) {
            sessions.insert(b.session);
            days.insert(b.day);
            s.total.add(&b.c);
            if let Some(m) = b.model {
                models.entry(m).or_default().add(&b.c);
            }
        }
        s.sessions = sessions.len() as u64;
        s.active_days = days.len() as u64;
        let all = s.total.tokens();
        s.models = models
            .into_iter()
            .map(|(m, c)| ModelStat {
                name: self.models[m as usize].clone(),
                share: if all == 0 {
                    0.
                } else {
                    c.tokens() as f64 / all as f64
                },
                c,
            })
            .collect();
        s.models.sort_by(|a, b| {
            (b.c.tokens(), b.c.replies, &a.name).cmp(&(a.c.tokens(), a.c.replies, &b.name))
        });
        s.favourite = s
            .models
            .iter()
            .filter(|m| m.name != "unknown")
            .max_by(|a, b| {
                (a.c.replies, a.c.tokens(), &b.name).cmp(&(b.c.replies, b.c.tokens(), &a.name))
            })
            .map(|m| m.name.clone());
        s
    }

    /// Messages per day over [`HEAT_WEEKS`] weeks, whole weeks from Monday, ending today (so the last column is
    /// short unless today is a Sunday).
    pub fn heatmap(&self, ws: Option<usize>, today: i64) -> Vec<HeatDay> {
        let first = today - weekday(today) - 7 * (HEAT_WEEKS as i64 - 1);
        let mut count = vec![0u64; (today - first + 1) as usize];
        for b in self.in_workspace(ws) {
            if (first..=today).contains(&b.day) {
                count[(b.day - first) as usize] += b.c.messages();
            }
        }
        let max = count.iter().copied().max().unwrap_or(0);
        count
            .into_iter()
            .enumerate()
            .map(|(i, n)| HeatDay {
                day: first + i as i64,
                messages: n,
                level: if n == 0 {
                    0
                } else {
                    (n.saturating_mul(4).div_ceil(max)) as u8
                },
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeatDay {
    /// Days since 1970-01-01.
    pub day: i64,
    pub messages: u64,
    /// 0 (nothing) to 4 (a quarter step of the busiest day shown).
    pub level: u8,
}

/// 0 = Monday.
fn weekday(day: i64) -> i64 {
    // 1970-01-01 was a Thursday
    (day + 3).rem_euclid(7)
}

/// "Tue 3 Nov 2026" of a day number.
pub fn date_label(day: i64) -> String {
    const UNIX_EPOCH_JULIAN: i64 = 2_440_588;
    let date = i32::try_from(day + UNIX_EPOCH_JULIAN)
        .ok()
        .and_then(|j| time::Date::from_julian_day(j).ok());
    date.map_or_else(String::new, |d| {
        format!(
            "{} {} {} {}",
            &d.weekday().to_string()[..3],
            d.day(),
            &d.month().to_string()[..3],
            d.year()
        )
    })
}

/// 1,324
pub fn grouped(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 950, 12.4k, 177.2M, 3.1B
pub fn compact(n: u64) -> String {
    for (unit, size) in [("B", 1e9), ("M", 1e6), ("k", 1e3)] {
        // 999,950 reads "1.0M", not "1000.0k"
        if n as f64 >= size * 0.99995 {
            return format!("{:.1}{unit}", n as f64 / size);
        }
    }
    n.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-03 (a Tuesday) as a day number.
    const DAY: i64 = 20_760;

    fn ev<'a>(
        session: &'a str,
        workspace: &'a str,
        ts_s: i64,
        kind: &'a str,
        agent: Option<&'a str>,
        payload: Option<&'a str>,
    ) -> UsageEvent<'a> {
        UsageEvent {
            session,
            workspace,
            ts_s: Some(ts_s),
            kind,
            agent,
            payload,
        }
    }

    const A: &str = r#"{"model":"a","provider":"p"}"#;
    const B: &str = r#"{"model":"b","provider":"p"}"#;
    const DONE: &str = r#"{"usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":30,"cache_creation_input_tokens":0}}"#;
    const NOCACHE: &str = r#"{"usage":{"input_tokens":100,"output_tokens":1}}"#;

    fn sample(tz: i32) -> UsageData {
        let mut b = Builder::new(tz);
        let t = DAY * SEC_DAY + 12 * 3600;
        for e in [
            ev("s1", "/w/one", t, "user.message", None, None),
            ev("s1", "/w/one", t, "turn.started", None, Some(A)),
            // a sub-agent's turn interleaved with the main one keeps its own model
            ev("s1", "/w/one", t, "turn.started", Some("x"), Some(B)),
            ev(
                "s1",
                "/w/one",
                t,
                "turn.completed",
                Some("x"),
                Some(NOCACHE),
            ),
            ev("s1", "/w/one", t, "turn.completed", None, Some(DONE)),
            ev(
                "s2",
                "/w/two",
                t - 10 * SEC_DAY,
                "turn.started",
                None,
                Some(A),
            ),
            ev(
                "s2",
                "/w/two",
                t - 10 * SEC_DAY,
                "turn.completed",
                None,
                Some(DONE),
            ),
            ev(
                "s3",
                "/w/two",
                t - 400 * SEC_DAY,
                "user.message",
                None,
                None,
            ),
        ] {
            b.push(&e);
        }
        b.finish()
    }

    #[test]
    fn ranges_workspaces_models_and_sub_agents_add_up() {
        let d = sample(0);
        assert_eq!(d.workspaces, ["/w/one", "/w/two"]);
        let all = d.summary(None, Range::All, DAY);
        assert_eq!((all.sessions, all.active_days), (3, 3));
        assert_eq!(all.total.messages(), 5);
        assert_eq!(all.total.tokens(), 45 + 101 + 45);
        assert_eq!(all.total.sub_tokens, 101);
        assert_eq!(all.favourite.as_deref(), Some("p/a"));
        assert_eq!(all.models[0].name, "p/b", "most tokens first");
        assert_eq!(all.models[0].c.cache_hit(), None, "never reported");
        assert_eq!(all.models[1].c.cache_hit(), Some(60. / 80.));
        assert!((all.models.iter().map(|m| m.share).sum::<f64>() - 1.).abs() < 1e-9);
        assert_eq!(d.summary(None, Range::Days30, DAY).sessions, 2);
        let week = d.summary(None, Range::Days7, DAY);
        assert_eq!((week.sessions, week.total.replies), (1, 2));
        assert_eq!(d.summary(Some(1), Range::All, DAY).sessions, 2);
        assert_eq!(d.summary(Some(1), Range::Days7, DAY), Summary::default());
    }

    #[test]
    fn days_follow_the_local_zone() {
        let late = DAY * SEC_DAY + 23 * 3600 + 1800;
        for (tz, day) in [(0, DAY), (60, DAY + 1), (-24 * 60, DAY - 1)] {
            let mut b = Builder::new(tz);
            b.push(&ev("s", "/w", late, "user.message", None, None));
            let d = b.finish();
            assert_eq!(d.summary(None, Range::Days7, day).sessions, 1, "{tz}");
            assert_eq!(d.heatmap(None, day).last().unwrap().messages, 1, "{tz}");
            assert_eq!(d.today(late * 1000), day);
        }
    }

    #[test]
    fn the_heatmap_is_26_monday_weeks_ending_today() {
        let d = sample(0);
        let h = d.heatmap(None, DAY);
        assert_eq!(h.len(), 25 * 7 + 2, "DAY is a Tuesday");
        assert_eq!(weekday(h[0].day), 0);
        assert_eq!(h.last().unwrap().day, DAY);
        assert_eq!(h.last().unwrap().level, 4);
        let old = h.iter().find(|c| c.day == DAY - 10).unwrap();
        assert_eq!((old.messages, old.level), (1, 2));
        assert_eq!(
            h.iter().map(|c| c.messages).sum::<u64>(),
            4,
            "400 days ago is outside"
        );
        assert_eq!(date_label(DAY), "Tue 3 Nov 2026");
        assert_eq!(date_label(0), "Thu 1 Jan 1970");
    }

    #[test]
    fn empty_and_corrupt_rows_never_fail() {
        let empty = Builder::new(0).finish();
        assert!(empty.is_empty());
        assert_eq!(empty.summary(None, Range::All, DAY), Summary::default());
        assert!(empty.heatmap(None, DAY).iter().all(|c| c.level == 0));
        let mut b = Builder::new(0);
        let t = DAY * SEC_DAY;
        let mut no_ts = ev("s", "/w", t, "user.message", None, None);
        no_ts.ts_s = None;
        b.push(&no_ts);
        for e in [
            ev("s", "/w", t, "turn.started", None, Some("not json")),
            ev(
                "s",
                "/w",
                t,
                "turn.completed",
                None,
                Some(r#"{"usage":{"input_tokens":"many","output_tokens":-4}}"#),
            ),
            ev("s", "/w", t, "turn.completed", None, None),
            ev("s", "/w", t, "something.new", None, None),
        ] {
            b.push(&e);
        }
        let s = b.finish().summary(None, Range::All, DAY);
        assert_eq!((s.total.messages(), s.total.tokens()), (2, 0));
        assert_eq!((s.favourite, s.total.cache_hit()), (None, None));
    }

    #[test]
    fn numbers() {
        assert_eq!(grouped(1_324), "1,324");
        assert_eq!(grouped(7), "7");
        assert_eq!(grouped(1_000_000), "1,000,000");
        assert_eq!(compact(950), "950");
        assert_eq!(compact(12_400), "12.4k");
        assert_eq!(compact(999_999), "1.0M");
        assert_eq!(compact(177_200_000), "177.2M");
    }

    #[test]
    fn a_home_without_a_database_is_empty_and_a_damaged_one_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        assert!(load(d.path(), 0).unwrap().is_empty());
        std::fs::write(d.path().join("synt.db"), "not a database, at all, no").unwrap();
        assert!(load(d.path(), 0).is_err());
    }
}
