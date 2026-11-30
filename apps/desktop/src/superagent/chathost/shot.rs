//! Development only (feature `shot`): the session chat on a sample conversation, offscreen, to a PNG.
//! `cargo run -p synthesis-desktop --features shot --example chathost_shot -- DIR` writes one PNG per [`Scene`]
//! (markdown, tool cards with a diff, code blocks, the permission card, a question, the plan).
//! The text is built here, never a real secret.

use std::{path::Path, sync::Arc};

use clap::Parser as _;
use gpui::{
    AppContext as _, Context, HeadlessAppContext, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, px, size,
};
use serde_json::json;
use synthesis_view::convo::{Item, ToolState};

use super::ChatHost;
use crate::engine::{Args, AskApproval};
use crate::live::{Dialog, DialogKind, Live};
use crate::superagent::tokens::{self as t, hsla};
use crate::tui_view::driver::LiveCfg;
use crate::tui_view::{Embed, TuiView};

struct Panel(gpui::Entity<ChatHost>);

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .font(crate::brand::ui_font())
            .size_full()
            .bg(hsla(t::BG))
            .child(self.0.clone())
    }
}

type Err = Box<dyn std::error::Error + Send + Sync>;

fn tool(
    id: &str,
    name: &str,
    summary: &str,
    input: serde_json::Value,
    diff: Option<serde_json::Value>,
    output: &str,
) -> Item {
    Item::Tool {
        id: id.into(),
        name: name.into(),
        summary: summary.into(),
        state: ToolState::Ok,
        preview: String::new(),
        output: output.into(),
        duration_ms: 340,
        file: None,
        diff,
        input: Box::new(input),
        status: None,
        exit_code: None,
    }
}

/// What the shot shows above the composer; `Idle` is the conversation alone, `Markdown` its rich reply.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    Idle,
    Markdown,
    Permission,
    Edit,
    Question,
    Plan,
}

const MARKDOWN: &str = "## What changed\n\nThe command now takes **`--json`**; the text output is **unchanged**. See [the notes](https://example.com).\n\n| Flag | Output | Exit |\n|---|---|---|\n| none | text | 0 |\n| `--json` | one object | 0 |\n\n### Next\n\n- run the tests\n- update the docs\n\n```rust\nfn report(json: bool) -> String {\n    if json { to_json() } else { to_text() }\n}\n```\n\n```bash\n# run the checks\ncargo test -p cli --features json | grep -q \"ok\" && echo $HOME\n```\n\n```diff\n@@ -1,1 +1,2 @@\n-print(report)\n+if json { print_json(report) }\n+else { print(report) }\n```\n";

fn sample(scene: Scene) -> Live {
    let mut l = Live::new();
    let idle = matches!(scene, Scene::Idle | Scene::Markdown);
    l.starting = false;
    l.busy = !idle;
    l.view.status.model = "anthropic/claude-sonnet-5-5".into();
    l.view.status.mode = "default".into();
    l.cwd = crate::superagent::composer::shot_repo()
        .display()
        .to_string();
    // the ring: 42 % idle, 90 % (amber) while a turn runs, 97 % (red) beside the question
    let used = match scene {
        Scene::Idle | Scene::Markdown => 84_000,
        Scene::Question => 194_000,
        _ => 180_000,
    };
    l.view.status.context.on_usage(used, 200_000, None, false);
    let diff = json!({"path": "crates/cli/src/status.rs", "added": 3, "removed": 1, "hunks": [{"lines": [
        {"tag": "-", "text": "    println!(\"{}\", report);"},
        {"tag": "+", "text": "    if args.json {"},
        {"tag": "+", "text": "        println!(\"{}\", serde_json::to_string(&report)?);"},
        {"tag": "+", "text": "    }"}]}]});
    l.view.convo.items = vec![
        Item::User("Add a --json flag to the status command and show me the change.".into()),
        Item::Assistant {
            text: "I will read the command first, then make the change.".into(),
            streaming: false,
            tainted: false,
        },
        tool(
            "t1",
            "Read",
            "status.rs",
            json!({"file_path": "crates/cli/src/status.rs"}),
            None,
            "fn run() {}",
        ),
        tool(
            "t2",
            "Edit",
            "status.rs",
            json!({"file_path": "crates/cli/src/status.rs", "old_string": "a", "new_string": "b"}),
            Some(diff),
            "ok",
        ),
        Item::Assistant {
            text: "The flag is in. Run the tests with:\n\n```bash\ncargo test -p cli status\n```\n"
                .into(),
            streaming: false,
            tainted: false,
        },
    ];
    if scene == Scene::Markdown {
        l.view.convo.items = vec![
            Item::User("Summarise the change.".into()),
            Item::Assistant {
                text: MARKDOWN.into(),
                streaming: false,
                tainted: false,
            },
        ];
    }
    let (kind, options) = match scene {
        Scene::Idle | Scene::Markdown => return l,
        Scene::Permission => (
            DialogKind::Approval(AskApproval {
                id: "a1".into(),
                agent_id: None,
                tool: "Bash".into(),
                input: json!({"command": "cargo test -p cli status\nrm -rf target/tmp"}),
                dialog: "permission",
                prompt: String::new(),
                reason: "This command removes files.".into(),
                origin: None,
                suggestions: vec![],
            }),
            vec![
                ("yes", "Yes"),
                ("always", "Yes, and don't ask again for cargo test"),
                ("no", "No"),
            ],
        ),
        Scene::Edit => (
            DialogKind::Approval(AskApproval {
                id: "a2".into(),
                agent_id: None,
                tool: "Edit".into(),
                input: json!({"file_path": "src/status.rs", "old_string": "print(report)", "new_string": "if json {\n    print_json(report)\n}"}),
                dialog: "permission",
                prompt: String::new(),
                reason: "This edits a file.".into(),
                origin: None,
                suggestions: vec![],
            }),
            vec![("yes", "Yes"), ("no", "No")],
        ),
        Scene::Question => {
            let q: Vec<synthesis_tools::Question> = serde_json::from_value(json!([{
                "question": "Which output should --json print?",
                "header": "Format",
                "options": [{"label": "One object"}, {"label": "One line per item"}],
            }]))
            .expect("a sample question");
            (
                DialogKind::Question {
                    id: "q1".into(),
                    questions: q,
                    cur: 0,
                    picked: vec![vec![]],
                    other: vec![None],
                    typing: None,
                },
                vec![
                    ("0", "One object"),
                    ("1", "One line per item"),
                    ("other", "Other"),
                ],
            )
        }
        Scene::Plan => (
            DialogKind::Plan {
                id: "p1".into(),
                plan: "1. Change the **status** command\n\n```diff\n-print(report)\n+print_json(report)\n```\n\n2. Report the result".into(),
            },
            vec![("yes", "Yes, go ahead"), ("no", "No, keep planning")],
        ),
    };
    l.dialogs.push(Dialog {
        kind,
        options: options
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        sel: 0,
        armed_until: 0,
        engaged: false,
    });
    l
}

pub fn render(path: &Path, scene: Scene, (w, h): (f32, f32)) -> Result<(), Err> {
    let text = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text,
        Arc::new(crate::brand::Assets),
        gpui_platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::register_fonts(cx);
        crate::theme::apply(cx);
    });
    let tmp = std::env::temp_dir().join("synthesis-chathost-shot");
    let cfg = LiveCfg {
        env: synthesis_config::Env::from_pairs([("HOME", tmp.to_str().unwrap_or("."))]),
        args: Args::try_parse_from(["synthesis-desktop"])?,
        project: tmp.clone(),
        granted: tmp.clone(),
        synthesis_home: tmp.join("home"),
        home: None,
        tz_min: 0,
        tui: Default::default(),
    };
    let win = cx.open_window(size(px(w), px(h)), move |window, cx| {
        let tui = cx.new(|cx| TuiView::live(window, cx, cfg, Default::default(), 0.));
        tui.update(cx, |t, _| {
            t.embed = Some(Embed {
                headless: true,
                ..Embed::default()
            });
            t.set_live(sample(scene));
        });
        let chat = cx.new(|cx| ChatHost::new(tui, window, cx));
        // the idle shot shows the edit's card open (its diff rows)
        if scene == Scene::Idle {
            chat.update(cx, |c, cx| c.toggle("t2", cx));
        }
        cx.new(|_| Panel(chat))
    })?;
    cx.run_until_parked();
    let img = cx.capture_screenshot(win.into())?;
    img.save(path)?;
    eprintln!(
        "wrote {} ({}x{})",
        path.display(),
        img.width(),
        img.height()
    );
    Ok(())
}
