# Spec: Desktop app (native GPUI): draft 0.2, phase 0

Replaces the archived spec (tag `archive/ui-before-removal`, `docs/specs/desktop.md`: Mode 1/Mode 2,
See also [super-agent.md](super-agent.md) (the Super Agent mode: layout, chat, session detail, phases S0-S3; design only, 2026-11-17) and [conductor.md](conductor.md) (the backend and safety design of its chat; not a mode).
onboarding, OS credential store). Owner request 2026-11-06; CLAUDE.md "Status" has the one-line note.

## 1. Goals and non-goals

A native GPUI app (no webview) for macOS, Linux and Windows that is the desktop version
of the TUI design, in this repo, running the Rust engine in process.

- One interface, plus a placeholder and Settings: **TUI** (the terminal-style tab, drawn natively from engine
  data, `cli.html` exactly), **Super Agent** (the former "Outcomes" tab, renamed back by S0 (2026-11-18): only two modes, TUI and Super Agent; design in `super-agent.md`; section "Super Agent tab" is its current build; code is `apps/desktop/src/superagent/outcomes/`, formerly `outcomes_view`) and **Settings**
  (a centred popup over the TUI view, section 6). The design reference is `~/Vibe/synthesis-cli-ui/cli.html` with the platinum
  palette (`docs/cli-palette.md`), not its blue/green. The first Super Agent view (`agent_view/`, built on `#view2`) was
  removed on 2026-11-07 by owner decision; its chat pane, diff/terminal/browser panes and project tree live on in
  the TUI view's centre panel.
- Non-goals (owner decisions): no launchpad/landing/Ask page; the TUI view is panels fed by backend events
  (an embedded terminal and a live browser are designed in `terminal-browser.md`); no desktop-control
  feature. API keys only (ADR-011): `SYNT_*` env, `{env:}`/`{file:}`, or a key saved from Settings (ADR-011 amendment 1,
  `config.md` §8; `settings-ui.md` slice 1).

## 2. Architecture

- Crate `apps/desktop` (`synthesis-desktop`, bin `synthesis-desktop`). `src/ui.rs` is the only file that
  paints; `engine`, `theme` are plain Rust, unit-tested without a window. All view state lives in
  `crates/synthesis-view` (below).
- `engine.rs`: `synthesis_app::run::prepare(.., Front::Native(Native { out, approver, input }))` builds
  the harness in process. The host supplies the JSONL event writer (parsed to typed `Envelope`s and sent
  to the window over a channel), the `Approver` (pending map answered by the UI) and the
  `InputProvider` (`ChanInput`: plan and question dialogs, answered by the window). `Front::Native` behaves like `Front::Cli` otherwise.
- `crates/synthesis-view` (`synthesis-view`): UI-agnostic view models and reducers, no terminal, no
  GPUI, no drawing. The CLI and the desktop both depend on it. One `state::ViewState` per
  session: `apply(&Envelope)` folds an event into every panel; `load_from_store(&Reader,
  &WorkspaceContext, &StoreLoad)` fills the store panels (and replays one session). Panels:
  `convo` (messages, tool cards, pending approvals, sub-agents, todo plan; moved from
  `apps/desktop/src/convo.rs`), `status` (`StatusModel`: context used/window, tokens in/out/cache and
  hit rate, cost, turns, tools, model/effort/mode, cwd, uptime; `SandboxStatus`, `ContextStatus` moved
  from `synthesis-cli-ui`), `usage` (`UsageHistory`, per-day history; moved), `workspaces`
  (`WorkspaceList`: root, label, session count, `+N -N` when the host marks the folder trusted;
  `SessionRow` with title or `(untitled)`, status, `updated_at`, `is_live`; empty and closed
  sessions hidden by `Reader::list_used_sessions`), `running` (`RunningList`: live sessions and
  `PeerRow`s from the `/peers` listing), `activity` (`ActivityModel`, `ToolsSkillsModel`),
  `topology` (`Topology`: stage pipeline Plan, Guard, Orch, Exec, Verify, Learn, and the
  user/core/guards/skills/agents/hooks/mcp/exec/memory nodes with state and counters), `model`
  (the transcript-shaped `Session` all of those read; moved from `synthesis-cli-ui-render`),
  `project` (git tree/diff scan with the trust gate; moved from `synthesis-cli-ui`), `sessions`
  (`list_saved`; moved). `synthesis-cli-ui` and `synthesis-cli-ui-render` re-export the moved items under
  their old paths and keep colours, layout and ANSI. Frontends decide `is_live` and the trust gate
  by closures in `LoadOpts`; the crate never reads the environment itself.
  Dependency note: `synthesis-view` still depends on `synthesis-cli-ui-base` (only for `is_js_space` and
  the bounded process runner `imgclip::RealExec` that `project` runs git with) and on
  `synthesis-harness` (only `sanitize_for_display`); moving both into a small base crate is follow-up.
- `theme.rs` reads the CLI's own tokens (`synthesis-cli-ui-render::theme`), so palette changes land in
  both UIs at once. Fonts: Google Sans and Fira Code, bundled (see "Typography" below), SIL OFL, licences in
  `apps/desktop/assets/fonts/*-OFL.txt`; icons: Lucide through `gpui-kit-assets`.
- Pins (exact): `gpui-pre =0.3.10` (the maintainers' snapshot of Zed's gpui), `gpui-component =0.8.1`,
  `gpui-pre-platform =0.3.10` with `font-kit`, `gpui-kit-assets =0.8.1`; macOS adds `gpui-pre-apple`
  with `runtime_shaders` (Command Line Tools only, no Xcode). Never mix with a git `gpui`.
- `gpui-base =0.8.1` is vendored in `crates/gpui-base` (`[patch.crates-io]`) with small hooks: the colour and weight
  of `**bold**` and a centred table head. `gpui-pre-apple =0.3.10` is vendored in `crates/gpui-pre-apple` for the
  weights of the variable font (see "Typography"). On the next
  gpui-component / gpui-base bump re-apply them: `crates/gpui-base/VENDORED.md`.
- Emphasis in chat (owner decision 2026-11-29; replaces the light-accent bold of 2026-11-24): `assistant_style` shows
  `**bold**` Medium in the strong text colour, headings SemiBold in that colour, table headers Medium. Speaker names,
  tool and plan titles and the chat header are Medium; bodies and lists are Regular. Super Agent uses the same style
  and may chain its own on it.

## 3. Build matrix

- `cargo build -p synthesis-desktop` (run `target/debug/synthesis-desktop`); `cargo test -p synthesis-desktop`.
- The root `Cargo.toml` has `default-members` without the desktop crate, so plain `cargo build/test`
  skip it. `--workspace` ignores `default-members`, hence the CI commands carry `--exclude synthesis-desktop`.
- CI (`ci.yml` job `desktop`, required by `ci-ok`): `cargo build`, `clippy -D warnings`, `test` on ubuntu, macos and windows. Linux needs the
  gpui-pre-linux system libraries (xcb, xkbcommon, wayland, fontconfig/freetype, Vulkan loader/headers for the wgpu renderer; the apt list is in
  the job); Windows is gpui-pre-windows (DirectX 11/DirectWrite). Client-side window controls (minimise/maximise/close) are missing for Windows and Linux.
- CI runtime smoke (same job, `scripts/desktop-smoke.sh`, build with `--features shot,test-provider`; artifact `desktop-shots-<OS>`: download it from the
  run's Summary page, unzip, open the PNGs). macOS and Linux render offscreen `tui-1400x900.png`, `tui-1000x700.png`, `settings-1400x900.png`
  (`--shot ... --view settings --check`: size is the asked one times a whole scale, more than 16 distinct colours, and a text edge density of at least 0.7%: a frame with layout and icons but no glyphs fails; a no-op text system gave 0.5%, real frames 1.1% to 3.2%); macOS uses headless Metal,
  Linux wgpu on lavapipe (`mesa-vulkan-drivers`). gpui-pre-windows has no headless renderer, so Windows launches the real app on `--sample` with
  `--exit-after-first-frame` and requires the "first frame drawn" line (log in the artifact; no PNG). Not proven: real window on macOS/Linux, a real GPU,
  HiDPI beyond the runner's scale, IME, input events, Windows pixels and Windows text (first frame only proves a draw). `gpui_platform` needs the `wayland` and `x11` features on Linux (off by default in gpui-pre-linux: without them the Linux build has a no-op text system and no window backend).
- Release (`release.yml` job `desktop`, `scripts/package-desktop.mjs`): archives `synthesis-desktop-<version>-<target>`; docs/RELEASE.md "Desktop".

  | Target | Runner | Archive | Contents | Status |
  |---|---|---|---|---|
  | aarch64-apple-darwin, x86_64-apple-darwin | macos-latest | zip | `Synthesis.app` (ad-hoc signed) | required |
  | x86_64-unknown-linux-gnu | ubuntu-22.04 | tar.gz | `synthesis-desktop`, `.desktop`, hicolor icons, README.txt | required |
  | x86_64-pc-windows-msvc | windows-latest | zip | `Synthesis.exe` (icon embedded, GUI subsystem in release) | required |
  | aarch64-unknown-linux-gnu, aarch64-pc-windows-msvc | ubuntu-22.04-arm, windows-11-arm | tar.gz, zip | as above | experimental |

- Names: the cargo binary stays `synthesis-desktop` (technical; it is not the `synt` command and there is no alias). Display name "Synthesis"
  (bundle name, window/app name in the menu, `.desktop` Name, `Synthesis.exe`). Bundle identifier `dev.synthesis.desktop`
  (`[package.metadata.bundle]`). Icons: `assets/icons/` (committed .icns/.ico/png, from `design/01-brand/app-icons`; the .icns builds a charcoal-gradient smoothed-corner (Apple-style continuous) squircle body of 864/1024 (Apple template 824, enlarged on 2026-11-19 and 2026-11-20) with the transparent logo (`design/01-brand/app-icons/synthesis-logo-transparent-1024.png`, ribbon about 77% of the body width), an inner edge rim/shade, a faint top sheen and a soft drop shadow in the margin (skipped below 64 px), regenerate with `swift scripts/make-macos-icns.swift`; .ico and PNG stay full-bleed); fonts are compiled in.
- No signing or notarization (no secrets in the pipeline). Started from Finder the cwd is `/`; the app then uses the home folder.

## 4. Phases

0. Shell (done): window, title bar (TUI, Super Agent, Settings icons), placeholders, palette, fonts, `Front::Native`,
   engine and reducer restored and green against the current crates.
1. Super Agent view on `engine` + `synthesis_view::convo` (send, stream, approve/deny), then TUI view panels from the same state.
2. Settings from `synthesis-settings` (model, permissions, appearance), stored-session resume.
3. Plan/question dialogs, browser/verification panels, Linux and Windows builds and CI jobs.

## 5. Known gaps

Wired: the input provider (plan and question dialogs, with "Other" free text), stored-session resume and the
model/resume pickers, every built-in slash command, image paste, and peer polling (`tui_view/driver.rs` `tick`
calls `Engine::peer_rows` every fifth second into `ViewState::set_peers`). Linux/Windows run in CI but no
maintainer has used them on a real machine (ConPTY is needed again for the planned embedded terminal, `terminal-browser.md`).

Chat rows follow the CLI's quiet-chat rules (`tui_view/chat.rs` `visible`, reducer in
`synthesis-view/src/convo.rs`, wording from `synthesis-cli-ui` `chat.rs`). Always shown: budget exceeded, failed
hooks, a browser login to confirm, a refused peer request, work a peer asked for, peer replies and agent
messages, a memory note waiting for review, a failed memory reflection. Internal rows (successful hooks,
memory retrieved/written/quarantined, peer listening/requests/threads/tool calls) are `Item::Internal`: drawn
only with `synt.tui.verbose`, never in `/focus`. A task that did not complete ends with a warning line
(`task unverified|blocked|cancelled`, `interrupted`) or an error line (`task failed`), followed by the checks of its
last verification report; `Done` is the only green end. An exceeded budget also shows as a status chip until the
next task. With `--worktree`, a chat notice and the Session panel (`worktree`, `branch`) give the path and branch;
the finish report (changes, cleanup) is a notice of the next session's chat (stderr on quit).

TUI view is LIVE (phase 2b-1): `engine.rs` mirrors `synt` (prepare + `round` + `Host`), `live.rs` holds the
dialogs/queue/history/focus rules, `tui_view/snapshot.rs` builds the painted `Snapshot` from `ViewState`,
`driver.rs` pumps engine messages (batched, one redraw per 16 ms), handles keys, completion, resume and
store refresh, `chat.rs`/`dialog.rs` paint the conversation and the permission/plan/question dialogs.
`--sample` keeps the sample data; `--shot ... --live SCRIPT --prompt T [--answer once|deny|always]` renders a
scripted (fake provider, `--features shot,test-provider`) conversation on the real engine. Not yet: Linux/Windows/IME
verification.

Slash commands (all built-ins are wired; `live.rs` `WIRED`, the CLI's semantics): `/files` and `/diff [file]` switch
the centre panel to its file explorer or diff tab (`/diff FILE` opens that file's diff) and post nothing in the chat;
the explorer needs no trust. `/peers` posts the CLI's table.
`/send` with no arguments opens a picker docked above the prompt (`send_pick.rs`, the `/model` dialog family): the
live peers of the polled listing (main agents, not this session, not unreachable) grouped by workspace, typing filters
(session, workspace, short id), each row with the Running panel's activity dot, the short id and the last activity
(the registry carries no time, so it is the window's own: now while running, else the poll that saw the state change;
none seen = gray). A pick sets a one-shot chip over the prompt (`to <workspace> > <session>`) holding the `ws:<key>/sess:<id>`
address; the next plain line goes there and a note echoes `sent to ws:abcd1234../sess:12345678..`. Esc (or Ctrl+T) clears
the chip, a command leaves it, a peer that left the listing holds the line with a notice. Peers off or none listed: the
picker's only row says how to enable them. `/send <address> <text>` is unchanged.
`/name` shows the name peers address the session by; it is fixed for the run (`--name`), as in the CLI, so it
does not rename the stored title. `/rename <title>` does (`synthesis_app::rename`, one validator for both frontends):
the title is trimmed, newlines collapse to a space, 1-120 characters, control/bidi/zero-width characters and
secret-shaped text are refused; it is stored with `Store::set_title` and shows at once in the Workspace and
Running lists; without an argument it shows the current title and the usage. `/focus [on|off]` hides tools, thinking, approvals and agent rows (user,
assistant, result and notices stay). `/permissions allow|remove RULE` edits the rules of this session only
(`is_well_formed_rule`, nothing is written to settings, as in the CLI; `remove` also drops deny/ask entries).

Typography (owner decision 2026-11-30; replaces "Inter for the whole app" of 2026-11-29, which spaced the terminal's
letters oddly; it overrides the "pixel-matched to `cli.html`" rule for typography only, the CLI app keeps the
terminal's own font). Three roles:
- Chat prose and all interface text: Google Sans (`brand::UI_FONT`), bundled as the variable font and its italic
  (axes `wght` 400-700, `opsz`, `GRAD`). `brand::ui_font()` switches `tnum` on (digits of one width) and `calt` off.
  Core Text alone would load only the default instance, so `gpui-pre-apple` is vendored with a patch that adds the
  500, 600 and 700 instances (`crates/gpui-pre-apple/VENDORED.md`).
- Code and commands everywhere (chat code blocks and inline code, command boxes and cards, ask-card command lines,
  diffs, the file viewer, tool and check output, quoted lines; TUI view and Super Agent): Fira Code
  (`brand::CODE_FONT`, Regular, Medium and Bold), without ligatures (it inherits `calt` off, so a command to approve
  reads character by character). `syntax::code`, `SelText::code` or `font_family(CODE_FONT)`; markdown reads the
  theme's mono family. A chat notice is set as code when it was laid out for a monospace (an indented line or a box
  drawing, `chat::preformatted`).
- Terminal pane: the system's monospace (`term_pane::term_font`): macOS Menlo; Windows Cascadia Mono, else
  Consolas; Linux the first installed of DejaVu Sans Mono, Liberation Mono, Noto Sans Mono; Fira Code when none is.
  The cell is that face's advance by its line height (ascent + descent, rounded down) at 13 px; a wide character
  takes two cells; block elements (U+2580-259F) are drawn as quads so they fill the cell; installed Nerd Fonts are
  the fallback for icon glyphs.
- Fitting without a window uses Google Sans's own advances (`brand::text_w`, `brand::char_em`) for interface text and
  `brand::CODE_EM` (0.6) for code; the file viewer hit-tests the shaped line (`filesel::shape`).
- Known limit: only macOS is verified. On Linux (`gpui-pre-wgpu`, cosmic-text loads a face at weight 400) the
  weights are expected to draw as Regular and are not patched; Windows (DirectWrite lists named instances: 400, 500,
  700, so 600 would take a neighbour) is unverified. The weight test is skipped there.
- `design_tests` keeps `cli.html`'s panel rectangles (their text is laid out by gpui's test shaper); the terminal grid
  test checks whole cells of the system face. The real shaper is tested through `text_test`.

TUI view (`src/tui_view/`), rebuilt 1:1 on the owner's design `~/Vibe/synthesis-cli-ui/cli.html` (owner decision
2026-11-07, "dung lai dung cli.html"): geometry is the design's, and so are the type sizes (12.5px / 1.55; the faces are in
"Typography"; panels radius 8, the height tiers (column breakpoints: see the column rule below) 750/610/860, the `fitRight` rules, the
topology modes A, B and T), only the colours are the platinum tokens. Panels: top bar; left Workspace, Running,
Session, Tools & Skills, Recent Activity, User Prompt; centre header (status, latest prompt, context bar, folder,
files | LOC), tabs chat | diff | terminal | browser | file explorer, conversation, prompt, transcript switch, mode
bar; right Synthesis Topology, Mission (only with a task list) + Context, Usage & Metrics; key hint footer. Shared chrome
(`widgets/chrome.rs`: top bar, panel, tabs, footer, chat header); the diff, terminal (today: command history, read-only, no PTY; the embedded
terminal is designed in `terminal-browser.md`) and browser panes are `widgets/panes.rs`, the file explorer `tui_view/tabs.rs`.

`synt.tui.panels.*` keys (unchanged, so no settings.json breaks): `session` = Session, `tools` = Tools & Skills,
`activity` = Recent Activity (prompts and agent activity merged), `tokens` = Context, `topology` = Synthesis
Topology, `usage` = Usage & Metrics; `mcp` has no panel any more (MCP is in the Topology card and the Tools &
Skills row) and is ignored. Workspace, Running, the chat (with the sub-agent transcript beside it), and the sub-agents
cannot be hidden (owner decision 2026-11-09). Mission (was Agent Status, the agent's task list; key `status`, also
`/panels mission`) is hideable, and shows only while the agent has a task list; `Convo::mission(now)` hides it 5
minutes after all tasks are done, a new list replaces the old, a resumed session clears it. The `* main` switch under
the prompt shows only while sub-agents exist: a row each, `name - state` left and `online - tokens` right; done ->
idle after 1 minute -> removed (with its transcript) after 5 (`synthesis_view::lifecycle`; online time freezes when it
finished; docs/CLI-APP.md has the details). The sub-agents are the Subagents card of Topology; while Topology is hidden a compact Subagents block
(`p-subagents`) takes its place, so the right column always exists and the chat no longer spans to the right edge.
`/panels` lists the panels with their state, `/panels hide-all` hides every hideable one, `/panels show-all`
shows them, `/panels <name> on|off` switches one; it applies at once and saves to `synt.tui.panels` in the user file
(atomic, via `SettingsStore`). The labels in
`synthesis-settings::UI_PANELS` name both the CLI and the desktop panel.

Data: `sample.rs` is the design's own sample (`STATE`), `snapshot.rs` builds the same `Snapshot` from the live
`ViewState`. Usage & Metrics rows come from `synthesis-view::usage` (`UsageHistory::metrics`: tokens, tool calls,
files modified, commands run, browser requests, MCP calls over the last 7 days; the bar is that week's share of the
last 30 days), counted per day from `tool.started` in `synt.db` (`synthesis-session::UsageDay`).

Design acceptance: `tests/design/cli-rects.json` holds `getBoundingClientRect` of the design's panels at 900x520,
1000x700, 1200x800, 1400x900 and 1920x1080 (headless Chrome, `cli.html` copied beside its assets); `design_tests.rs`
lays the sample out in GPUI at the same sizes and compares (1px; 1.5px for panels of text rows, because gpui rounds a
19.375px line box up to 19.5px; wider only where Chrome and gpui wrap text differently, listed in `tol`). Run
`cargo test -p synthesis-desktop --lib design_ -- --nocapture` for the table. Offscreen PNG: `cargo run -p
synthesis-desktop --features shot -- --shot out.png --size 1400x900 [--hide session,tools,...]` (headless
Metal/wgpu, no window server); `node scripts/design-compare.mjs <ref-dir> <shots-dir> <out-dir>` writes
[design | app | difference] images from Chrome renders of `cli.html` (`ref-WxH.png`) and the shots.
Core node (owner decision 2026-11-17, a DEVIATION from `cli.html`): in the trunk list (mode T) the SYNTHESIS bar is taller than the design's 24 px bar: up to 46 px with a 34 px logo (design 14) and a 16 px label (design 10.5), taking the height the minimum rows (19 px, 15 px in a short panel) leave and shrinking back to the design's 24 px (logo 20, label 14) and 20 px (logo 16, label 12) bars when the panel is short. The design rects still hold at the design's grid sizes (168 px high: the 20 px bar). The same decision scales the GRID modes A and B: logo 0.5 x side (A, cap 96 px) and 0.48 x side (B, cap 56 px) instead of 0.4/0.38 (caps 76/44), and the title one type step larger (A 16/14/12 px instead of 14/12/10.5, B 13/11 instead of 11/9.5); the fit rules (tag, then sub line, then title dropping, finally logo only) still keep the content inside the card.
Column rule (owner decision 2026-11-07, an approved DEVIATION from the proportions of `cli.html`, whose 250|1fr|500 gave
the chat 43% of a 1400px window): the chat column (tabs, conversation, prompt, mode bar) is at least 55% of the window
width at every width and fills the content height. `layout::cols`: left column 250 from 1400, else 220; right column
clamp(300, 24% of the width, 420), so the side columns stop growing at 670px and the chat takes the rest (63% at 1920,
79% at 3440). The right column is inline from 1280 and below that a slide-over drawer (button with the topology icon at
the right end of the top bar, Cmd/Ctrl+I, click on the dimmed chat closes it); the left column is inline from 1000 and
below that a drawer too (folder icon, Cmd/Ctrl+B). Drawers are closed by default, one at a time, drawn over the chat
(`--drawer left|right` for `--shot`). Hidden `synt.tui.panels.*` panels give their space to the chat. All other
metrics are the design's; `design_tests.rs` keeps the Chrome rects as the reference for everything except column
x/width (and the wrapping of the right cards in the narrower column), and `chat_share`, `drawers` and
`topology_fits_the_narrow_column` encode the rule. Known: at 300-336px the Context card clips a long `tokens` row.
Narrow-window polish (audit `docs/ui-audit-2026-11.md`, deviations from `cli.html`, only below the widths where it
fits): the top bar drops whole chips that do not fit and ends with a `...` chip (`chrome::fit_chips`; `cli.html` clips them
mid-glyph); a docked dialog (Trust, approval, pickers) is not taller than its column, so the prompt stays on screen:
its text box and option list shrink and scroll, and a line `down-arrow more ...: scroll` shows while text is below the
fold; "approval needed" in the title bar has a fixed line box and only its dot blinks; a side panel body that is cut
(Tools & Skills, Recent Activity, Workspace, Running) fades out at its bottom edge; the `/model` picker lists only the
metadata the provider gave; `chrome::dim` is `#8E8F93` (docs/cli-palette.md). At the reference sizes of `design_tests`
nothing of this changes the rects. Shot flags: `--live SCRIPT` without `--prompt` (empty chat), `--hide-all`, `--bare`
(Files and Browser tabs unseeded).
Fenced blocks in assistant messages (desktop extension, owner request 2026-11-23; `cli.html` has no such design, so this is the
one place the chat departs from it, and only inside a message with a fence): each block is its own section with a header
(kind and language) and buttons: COMMAND (Copy, Run in terminal), CODE, DIFF (`+` green, `-` red, `@@` blue, file headers
strong; the diff tab's colours) and TEXT (Copy). Classification is pure (`synthesis-view/src/codeblock.rs`, shared by the
TUI view, the Super Agent session chats and the conductor chat, which has Copy only): a shell label, or an unlabelled block
whose every line looks like a shell command; an agent's `/slash` command and prose stay text. Run in terminal types the
command into the person's shell (TUI view: Terminal tab; Super Agent session: the sidebar Terminal segment) only from a
real single mouse click, 400 ms after the block was drawn whole, never while the message streams; Run
always asks for approval (owner decision 2026-11-24, "Run asks for approval, and only then runs"): the first click only
arms it and turns the button into the approval control ("Approve and run", "Approve and run N lines", "Approve: risky
command, run anyway" or "Approve: untrusted content, run anyway", the last two in the danger colour), and nothing is sent
until a second real click on it at least 400 ms later (same rules as the first: hover rest, quiet layout, not streaming,
block unchanged). The approval lapses after 15 s, when the text changes, when another block is clicked, when the pointer
leaves the control, or on any scroll or layout change; Esc cancels it and never approves (`Gate::cancel`). Copy stays one click. A block with invisible or bidi
characters is shown escaped with no buttons. The terminal's output never goes back to the engine. Messages without a fence
are unchanged; no design_tests/shot baseline contains a fenced assistant message.
Run safety, after the security review: a block longer than what is drawn (400 lines or 16 KiB) or with a tab is Copy only;
a command block shows exactly the text that Copy and Run take (prompts stripped), the text as written follows dimmed when
different; clicks are ignored while any message streams or a turn runs, within 500 ms of a scroll or layout change of the
transcript, and unless the pointer rested on the button 300 ms; a message written after a web, browser or MCP tool ran in the
session (`Item::Assistant.tainted`, sticky) asks twice for every command and says "based on web/untrusted content"; a
many-line command goes only to a shell that takes a bracketed paste; Run always uses a shell tab (never the agent's log
view) and the pane says "Sent to terminal N" or "Queued until the shell is ready". The risky list (`codeblock::risky`) is a
DENYLIST (deletion, privilege, pipes into interpreters, uploads and downloads, inline interpreters, paths and URLs outside
the project, installs, destructive git, deploys, truncating redirects, quote tricks): it widens what asks twice, it does
not prove anything safe. Whether to invert it to an allowlist of programs is an owner decision, not taken.
Scope of the taint: web, browser, MCP and sub-agent (Task/Agent) tools, from any agent, sticky for the session; it is derived
from the stored events, so a resumed session replays it. What the model read from a file or a mention is NOT tracked
(file-borne injection): there the risky list and its "Approve: risky command, run anyway" label are the only defence. The list also flags disguised command
words (quotes, backslashes, `$`, globs in the word that names the program), joins `\`, `^` and backtick line continuations
before matching, and the Windows and macOS tools that change the system (registry, tasks, script hosts, launch agents).
Accepted risk: Run of model-authored commands under prompt injection: the approval click shows the exact command that will
run (displayed == run) and risky/tainted ones are labelled and coloured, which mitigates but does not eliminate it (the
person can still approve a bad command); local automation can synthesize two real clicks.
Chat copy and menu (`tui_view/chat_sel.rs`): Cmd/Ctrl+A in the chat tab (input empty, or a chat selection exists)
selects the whole conversation. The list is virtual, so this is a flag: the rows built tint like a selection, a pill says
so, and Cmd/Ctrl+C copies the transcript assembled from the same items and `toolview` cards the rows paint (same
redaction and sanitizing; rows the quiet-chat rules hide are not in it; a collapsed card copies what it shows), capped at
2 MB with a notice. Esc, typing or a click in the chat drops it. Right-click on a row opens the explorer's menu widget
(`quote::menu_overlay`) with Copy (pointer selection, or all when select-all is on), Copy message, Copy code block (all
fenced blocks of that assistant message) and Select all; unavailable rows are dimmed. Thinking, plan and check cards,
approval prompts and the quote blocks of user messages are selectable. With the header hidden, a strip over the input
carries a handle per slide-over column that has no other opener (with Cmd/Ctrl+B and Cmd/Ctrl+I) and the `N need you`
count the header chip would show; with the header shown nothing changes (cli-rects untouched). Shot flags: `--attach-image
FILE.png`, `--focus chat|input|panel|none` (a bare `--focus` is still the quiet-chat switch), `--active-window true|false`.
Not ported: topology mode L (tall and narrow falls back to T). The "Latest user prompt" scrolls (16s, repeating,
`synt.tui.motion`) only when it does not fit.

Window shell (`ui.rs`): a 30px title bar over the content, no side rail. The bar follows the design's chrome (`index.html` `#chrome`)
(`#chrome`: `.cb` buttons 26x22, radius 6, hover and pressed backgrounds): the app mark and drag region on the left,
the TUI and Super Agent icons in a group, then the Settings gear; each has a tooltip with its shortcut (Cmd/Ctrl+1,
Cmd/Ctrl+2, Cmd/Ctrl+,). Super Agent v7 (2026-11-17, `super-agent.md` section 2.0, wireframes `super-agent-v7-1.svg`/`-2.svg`; **amended by owner decision 2026-11-21**: in the v3 mock the back and forward buttons sit in the rail's top row beside the traffic lights, the open frames are tabs in the title row from the rail's right edge, there is no breadcrumb, Settings is the title-bar gear (the Settings view is kept), see `super-agent-s1.md` section 5): in the Super Agent mode the bar also has three buttons at the left (collapse/expand the rail, back, forward) and a breadcrumb; the `TUI | Super Agent` buttons stay at the right next to the gear, as in the TUI view, and the badge of waiting things is on the Super Agent button. The content below is the design's 1400x900 etc. exactly (the bound tests lay the view out
without the bar; `ui::tests` checks that the bar adds 30px above it and nothing beside it). macOS: transparent
native title bar with the traffic lights at (14, 9) and 78px reserved for them. Windows and Linux: client-side
decorations, the bar is the drag region (`WindowControlArea::Drag`) and draws minimise / maximise / close
(`WindowControlArea::Min|Max|Close`, close hovers red). Not verified without a real window on each OS.

The in-window title bar takes the window's ground colour at the window opacity (`synt.tui.opacity`) and has no divider line under it, so bar and content read as one surface.

Session switch (instant preview, owner request 2026-11-10; `tui_view/driver.rs` `preview_row`, `Live::preview`): moving the Running selection (arrows, Tab into the panel, a click) shows that session's STORED conversation in the chat at once and starts nothing. It is read-only: `Live::convo()` returns the preview, the engine and its pump keep running on the open session. The conversation is replayed from the store off the UI thread (`load_convo`: events only, no session listing, no messages, no engine) into an LRU of 8 (key: session id + the row's last-activity time, so a changed session is read again); the rows next to the selection are read ahead. Until a read ends the chat keeps what it shows (no spinner, no loading text); a cached session shows in the same frame. The engine starts lazily, through the unchanged `switch()` (so `engine_switch_blocker` and the 5 s `switch_armed` rule for a running task still decide): on Enter on the row, on a click followed by Enter, or on the first line typed (`hold_for_engine`: the line is held in `after_start`, the box is cleared, and the line is handled by `dispatch` once the engine is attached; a refused start leaves the text in the box; a failed start returns it to the box). A line typed while any engine start is in flight is held the same way (it was dropped before). Moving the selection never tears down a running session. The Recent Activity click does nothing while a preview is shown. The `new workspace...` and `new session...` rows are the last row of their lists (`Live::ws_new`, `run_sel` past the sessions): selectable and lit, they show the empty chat (welcome) and create nothing until Enter or a click.

Workspace focus (owner decision 2026-11-24; `tui_view/select.rs`, `Driver::follow_workspace`; supersedes "only the chat is previewed"): one selection, (workspace, session), drives the chat pane, the top bar, the SESSION and CONTEXT panels and the Running list. Selecting a workspace (arrows in the Workspace list, a click) at once lists ALL its sessions in Running (the list order stays the stable creation order of `docs/CLI-APP.md`; running sessions are told apart by their dot, not moved to the top) and picks the session to show with `select::pick`: if any session is running (a process holds it), only the running ones are candidates; among the candidates the workspace's LAST ACTIVE session, else the one with the newest activity (`SessionRow.mtime`, the store's session timestamp, always set; the earlier row on a tie); no session at all: a new draft (the welcome chat). Nothing is random. "Last active" is kept per workspace key in `desktop-state.json` (`scopes.<scope>.active`, `last_session::{load,save}_active`, local store only) and is set when a session is selected, started (engine attached) or sent to; a missing or deleted id falls back to the newest-activity rule. The chosen session's stored transcript is shown at once (cache, else read off the UI thread; same replay and size limits as the session switch; no engine). Reads start 120 ms after the last selection (`DEBOUNCE_MS`; a later selection cancels the pending reads, a result for a session no longer wanted only fills the cache) and the chat head says `loading` meanwhile. While the chat shows a session that is not the open engine's, the top bar (workspace, session, `-` for model and context), the chat head path, the footer's workspace chip, SESSION (`not started`, mode/model/context/tools/uptime `-`, cwd = the workspace folder; the store keeps no model or mode per session to show) and CONTEXT (`-`) describe that selection, not the open engine; Recent Activity, the topology and the other panels still show the open engine. Navigation never starts an engine, runs a model or shows a trust dialog: the engine starts on the first sent line (or Enter on a Running row) in the selected session's folder, and the folder trust decision appears then. A line typed into the draft of a workspace starts a new session in that workspace's folder (`Action::New`, selected workspace). Other workspaces' running sessions are never stopped by moving the selection. Keys: arrows (and Home/End/Page keys) in a list move the selection and the chat follows, but the keys and the cursor stay in the list: arrow travel never moves the input focus, also through a workspace with no session; a printable key typed in a list does nothing; Tab is unchanged (chat, Workspace, Running, chat). The composer takes the keys only on Enter in a list, a click on the already highlighted session row, or a click inside the chat pane; Enter on a Workspace row and that click also open the previewed session (or the workspace's draft) like Enter on a Running row, because the diff, terminal, browser and file explorer tabs have nothing while a session is only previewed (not for a row another process holds); a plain click on a workspace or session row only selects and loads. Esc on an empty composer gives the keys back to the list they came from. The chat pane wears the focus frame while it holds the keys and while a list holds them and the chat follows it (`select::chat_highlight`, a pure function). Creating a workspace (`new workspace...`) still starts its session and focuses the composer once it is live. Row order is fixed (owner decision 2026-11-24): a session keeps its place (creation order from the store); running, status and activity change only the dot, the age and which row is highlighted, never the position (test `running_or_activity_never_reorders_the_session_rows`). The Workspace list is fixed the same way: folders are ordered by their OLDEST session's creation time, newest folder first, the empty current folder last, then the key (`WorkspaceList::load`; test `folders_keep_their_order_when_a_session_is_touched_or_added`); a click, focus, send, running state or mode switch changes no timestamp that feeds it, and a new session in a folder does not move the folder (a brand-new folder joins at the top). On top of that the order is remembered across restarts (owner decision 2026-11-24): `scopes.<scope>.order` in `<synt home>/desktop-state.json` (schema still `version` 1, new key `{"workspaces": [workspace key], "sessions": {workspace key: [session id]}}`; keys are the folded workspace keys already used; ids and folder keys only, no secrets; same atomic private write as `last`/`active`, WSL scope `wsl:<distro>` in the host's file like `active`). `last_session::settle` applies it after each store read (off the UI thread): known entries keep their place, a new folder or session joins where the load rule puts it (before the known ones; the empty current folder last), entries of deleted folders and sessions drop out, a missing or damaged file falls back to the computed order (test `the_display_order_survives_a_reload_and_a_new_item_joins_without_moving_the_rest`). "Last active" is kept per scope in `desktop-state.json`: `local`, and `wsl:<distro>` for a WSL engine (`last_session::scope`; the distro name is only a JSON key, the map is loaded when that engine attaches, so a local and a WSL workspace never share entries); a remote engine without a distro keeps nothing. Sessions that move between the Super Agent and the TUI: see "Mode switch" at the end of this spec. Not claimed for the terminal CLI app: it keeps its own Tab/Enter model (`docs/CLI-APP.md`).

Centre tabs (`TabState`, kept per session id, so a session left and resumed finds its tabs as they were; the strip
shows counters; Ctrl+1..5 switch, Esc returns to the chat, PageUp/PageDown scroll the pane):
- diff: the session's changed files (`AgentPanes.files`) with `+N -N`; the newest opens by itself, a click expands a
  file's syntax-coloured diff; `/diff FILE` opens that file.
- terminal: the command history (`AgentPanes.commands`, from `process.*` and Bash tool events): command, exit code,
  duration, output tail, running state. Read-only, not a terminal today; the embedded terminal is designed in `terminal-browser.md`.
- browser: the page, the selected saved screenshot (`browser.frame`; the latest by default, history rows select
  another; a PNG inside the session's artifact folder only, <= 8 MiB) and the browser calls with state and duration.
  Saved screenshots only today; live frames are designed in `terminal-browser.md`.
- file explorer (user scope, no trust needed: the agent never reads it): the tree is `project::tree`
  (`synthesis-view`), in `tui_view/explorer_tree.rs` and `tabs.rs`; Super Agent's Files pane is the same code. Changed
  files are marked M/A/D/?, a click previews a text file read-only (<= 256 KB and 2000 lines; refuses paths outside the
  folder, links out of it, secret files and binary content). The Trust dialog is `/trust ask` (a session trust is kept
  for every session of the same folder while the app runs). The diff tab reads the session's own change events, no git.
  (The CLI's `/files` and `/diff` text still use the bounded `project::scan`.)
  - **Reading.** A directory is read only when it is opened, off the UI thread, WHOLE: no entry cap, no "N more" row,
    no "generated" folding. Entry types come from `readdir` (no `stat` per entry). Sorted once: folders first, then
    case-insensitive natural order (`f2` before `f10`), no allocation per comparison. A large directory shows what has
    been read at 2000 entries and at every doubling, with a "reading, N entries so far" row. Closing a folder cancels
    the reads under it. Links are listed as links and never entered (a handle plus one `openat` NOFOLLOW per component
    on unix), so link loops cannot happen.
  - **Rows.** The visible tree is ranges into the cached listings (`Visible`): building it costs a binary search per
    open directory, whatever their size, and only the rows on screen become elements (`uniform_list`).
  - **Git.** One `git status --porcelain=v1 -z --ignored --untracked-files=normal` per scan in a trusted folder
    (hardened wrapper, 64 MiB and 20 s bounds, a note row when either is hit), mapped to entries by path. Ignored
    entries are LISTED and dimmed (owner request 2026-11-29; before they were hidden), except secret-shaped names and
    `synt.secrets.deny` matches, which stay hidden as before; an ignored LINK is judged by where it leads too.
    Non-ignored secret names are listed as before (content withheld by the preview). Note: an ignored file with an
    ordinary name is now listed and can be previewed, but when its text holds what looks like a secret (the check
    that withholds diffs) it is neither copied nor quoted.
  - **Secrets and sub-folders.** The explorer, preview, quote, diff, Source Control, search and the engine's
    `fs.*` ask the policy about absolute paths against the WORKSPACE folder, so a session opened in a folder below
    it keeps the workspace's deny patterns; `git status` paths are made relative to the session folder. Preview,
    quote and diff judge the path as named and where it leads (secret names, credential folders, patterns). On unix
    the window's preview opens the checked file with no link followed, as the engine does (it still shows files
    with other hard links, which the engine refuses).
  - **Cache.** Opened directories stay cached. A scan after a change of git's answer, and Refresh, read the open
    ones again; otherwise (opening a cached folder again, a scan with the same answer) a folder is read again only
    when its modification time changed. There is no file watcher: a change nobody triggers a scan for shows on the
    next scan, on reopening the folder or on Refresh. Selection, open folders and scroll position survive.
  - **Search by name** (the magnifier in the FILES header): a background walk of the whole folder, nearest the top
    first, any case (a query with `/` matches paths), results streamed and virtualized with "still scanning (N
    entries)" until it ends. It skips only version-control directories (`.git`, `.hg`, `.svn`) and hides what the
    tree hides. It stops at 10 000 matches and says so. Each change of the query cancels the walk and starts another
    (no index). Up/Down, Enter, Esc. Not available in WSL mode.
  - Not shown: names that are not printable text (counted in a row), as before.

### Feature gaps against the CLI (view-model status)

Done in `synthesis-view`: workspaces and sessions, running/peers, usage, status, topology, activity,
tools and skills, conversation. Not done, with where the data would come from:

- Browser screenshots: done as history, not a live stream (live frames are planned, `terminal-browser.md`). `browser.frame` (path, origin, w, h, bytes) feeds
  `AgentPanes.frames` and `.screenshot`; the file is opened only through `viewable_screenshot`.
  `Event::BrowserLoginRequired` is already in the stream and can be shown. Page title changes are not an event.
- Commands tab: `process.spawned|output|exited` (Bash, terminal_spawn) give the real exit code and background
  rows; `[exit code N]` parsing stays as the fallback for old sessions. A background process nobody polls
  again never gets `process.exited`. Verification: `verification.check.started|finished` give per-check progress (a card in the chat with one row per check, 5-line clamp for the output tail of a check that did not pass; a line in Recent Activity); sessions recorded before them show the one-line `verification.completed` as before.
- `/rewind`: done (`apps/desktop/src/rewind.rs`, `tui_view/rewind.rs`). It is `synt rewind` with a dock in place of flags, and
- `/close-workspace` (desktop only; `apps/desktop/src/close_ws.rs`, `Store::close_workspace`): closes every listed session of a workspace (`sessions.closed_at`; nothing deleted, `/resume <id>` opens one) after a dock confirmation (Cancel selected, Esc cancels, needs engaging like the bypass confirmation) that names the workspace and path, the count, the running sessions with their age, and that running tasks are cancelled. Sessions whose lock another live process holds are never closed and are listed as such. The open folder goes through the engine restart (the confirmation stands for the second press that cancels a running task) and lands on a fresh session in the same folder; the Workspace panel's `x` button (every row but the open folder) closes another folder in the store only. Refused while another dialog is open and, for the open folder, while a rewind is open (`engine_switch_blocker`). At confirm time the ask-time checks run again (`Live::confirm_close_workspace`): the workspace gone or a blocker now applies refuses with a note; a different open/not-open state or session list (id and kind) re-opens the dialog instead of closing. The open folder's dialog names the queued prompts and open dialogs the restart drops. `Store::open` (used to write) creates or tightens the home directory (0700), the database file and migrates the schema to the latest; it prunes nothing (empty-session pruning runs only at the first start of an engine). Folders that differ only by case on a case-sensitive volume are merged by `fold_dir`, as in the existing lists. Not in the CLI.
  it uses the same code (`synthesis_app::rewind::{load, plan, apply_confirmed}`), so the containment is the CLI's: only files
  inside the session's workspace roots (parent resolved, `..` and relative paths refused), never a symlink or non-regular file,
  never a secret-masked snapshot, never a file changed since the run (the desktop has no `--force`). Steps: (1) a picker of the
  session's checkpoints (name, time, message count, file), a dry run is always next; (2) the exact files as CLI rows
  (`restore`/`remove`/`skip`, path, size), grouped, 5 rows per group with Show more; (3) a confirmation docked above the prompt
  that says how many files are overwritten and deleted and that it cannot be undone beyond the checkpoint. Cancel is the
  selected default and Esc; Enter and digits are ignored until the person engages the dock (arrows, Tab, a click) and for 400 ms
  after it appears, so type-ahead cannot approve it. Refused with a reason while a task runs, compaction runs, a dialog or queued
  prompt is pending, or another `/rewind` is open; checked again at apply. Apply plans again right before writing and writes
  nothing if the plan is not the one shown. The result row gives counts and each failed file; the Files tab is scanned again and
  the Diff tab drops the files that are back. Like `synt rewind` it puts back files only: the conversation history stays.
  Every path in a checkpoint is untrusted: a snapshot is written back only if it hashes to the sha256 stored with the
  checkpoint, a file is deleted only if the checkpoint recorded it as absent before the run (older checkpoints without
  either are listed under "Will NOT be touched"), no directory on the path may be a symlink or junction, a session whose
  workspace root is `/`, a drive root or the home directory is refused (the desktop has no `--allow-wide-root`), and each
  file is checked again right before its own write. One apply per session at a time (lock file). While a rewind is open
  or writing, nothing switches the engine (`/resume`, `/model`, `/new`, `/close`, `/open`, restarts), and `/rewind` is
  refused while a background command or sub-agent runs. A partial apply says PARTIAL and lists the failed files.
  A rewind step that does not answer within 2 minutes frees the prompt and engine switches again (with a note to check the
  Files tab). Checkpoints come from the file tools only: Bash moves, renames and deletes are not tracked and are not
  restored. `Live::engine_switch_blocker` is the one check every engine switch or restart must call.
  Limits: the hashes and the proof live in the session store next to the rows, so a program that can write the store can
  forge them (whether the store is outside the agent's write scope is a sandbox decision, R7); a write by a process outside
  Synthesis between the last check and the rename (a directory swapped for a link) is the CLI's documented race.
- `/clean` (desktop only): permanently deletes stored sessions. (1) A dock picker of three scopes with live counts computed off the UI
  thread (sessions, workspaces that lose their last session, event rows, bytes on disk with screenshots / checkpoint snapshots / logs):
  "Closed sessions, and empty ones older than 1 hour" (`closed_at` set, whatever its history, and a closed-then-resumed session still qualifies because `closed_at` is never cleared; or no message and no task and older than 1 hour), sessions not updated for 30 days, and ALL
  sessions. Cancel is the first row and the selection; Esc cancels; Enter and digits are ignored until the person engages the dock and for
  400 ms after it appears. (2) A confirmation that lists what is DELETED PERMANENTLY (session rows and their events, messages, tasks, tool
  calls, approvals, processes, checkpoints and rewind snapshots, screenshots, logs, and `$SYNT_HOME/sessions/<id>/`) and what is NOT touched
  (settings, auth and env, memory store, trust records and `trust.key`, model cache, logs outside sessions, the Node transcript copies
  under `projects/`, project files, the current and running sessions). Rows: Cancel, a "Back up synt.db first" toggle (default on),
  Delete. Scope "all" also needs `delete` or `clean` typed into the field: letters are taken only when the dock is engaged and armed, so
  type-ahead cannot spell it; the scope row shows messages and events that go; the confirmation says copies remain in `projects/*.jsonl` and in the backup (which holds ALL sessions, tool output included, and is never auto-deleted); the Delete row is disabled until it matches. (3) `Store::clean` (crates/synthesis-session/src/clean.rs):
  protected are the open session, every session whose `lock` is held (this process or another) and the whole parent/child tree of those;
  a session with a child that stays is kept; every session's lock is probed (a running parent or child outside the scope protects its tree), the absence of a directory or lock is re-probed inside the transaction, `backups/` is checked for ownership and set to 0700, and `updated_at` is always the store's own fixed-width UTC text (an import goes through `create_session`; NULL never matches); a `sessions/<id>` that is a link or has a non-regular lock is skipped, never followed. Only
  ids shown in the confirmation are deleted, each in its own transaction taken under its lock and re-checked (scope, no children), the
  directory removed only after the rows are gone (`remove_dir_all` unlinks links inside, never follows them). The backup is
  `VACUUM INTO $SYNT_HOME/backups/clean-<time>/synt.db` (0600, dir 0700, `quick_check`ed; a failed backup deletes nothing); artifact
  directories are not copied and the backup holds the deleted conversations. The result row gives deleted / skipped running / kept / failed
  counts, bytes freed and the backup path; the Workspace / Running / Recent lists are read again. While a `/clean` is open or running no
  prompt starts and no engine switch happens (`Live::engine_switch_blocker`). The 10-minute timeout frees the flag only for the counting step; a deletion keeps prompts and engine switches blocked until it reports (a note says it is still working); it is refused while a task, dialog, queued prompt or
  `/rewind` is pending. Not done: directories under `sessions/` with no row (left by a crash) are not swept; `synt.db` is not VACUUMed (the
  file does not shrink; freed pages are zeroed and the WAL truncated); the CLI and `synt` have no `/clean`.
- Settings: done. Write API in `crates/synthesis-settings-ui`, the popup in `apps/desktop/src/settings_view` (section 6).
- Multi-session tabs: TODO. `ViewState` is one session; tabs are a `Vec<ViewState>` keyed by session id
  in the desktop, fed by one event channel per `engine` run. Needs the engine to host several sessions.
- Peers refresh: done. `ViewState::set_peers` takes the harness rows; the desktop polls the `peer` listing every
  fifth second (`driver.rs` `tick`, `Engine::peer_rows`).
- Uncommitted `+N -N` needs the host's trust decision per folder (`LoadOpts::trusted`) and runs git
  with a 5 s limit per call, so load off the UI thread.
- Interactive PTY: reversed 2026-11-16 (was: not wanted): native embedded terminal, see `terminal-browser.md`.

### Super Agent switch in Settings and the bundled `synt`

Naming (owner decision 2026-11-18, `docs/specs/super-agent.md`, PR #170): the tab is **Super Agent** (renamed in S0, done); module and type names (`superagent/outcomes`, `OutcomesView`) keep "outcomes" on purpose (the thing is the outcome, ADR-021).

- **Scope note.** The 2026-11-17 owner decision 4 ("enable does not write the setting") applies to `synt outcome enable`, which is unchanged. The desktop Settings row and the guide write the user setting only after the explicit two-step confirm, by the owner's request of 2026-11-17 for an in-app enable. The confirm re-reads the files first, so a managed lock that appeared while the dialog was open refuses the write.
- **Late replies.** Every migration confirm is numbered and its reply carries the number. A reply of a confirm whose dialog is gone (Esc while it ran) or of an older one never lands in a newer dialog: the screen says "Migration was started and completed; checking..." or "Migration was started and reported: ..." instead (cleared by the next list or the next dialog).
- **Dialog never stuck.** Esc and Cancel close the guide even while a step is on its way (the request is not recalled, its reply is still applied); a migration request that reaches a migrated store or an unconnected worker is answered with an error; a worker that has ended reports it at once.
- **Settings row** "Super Agent (orchestrator)" (Execution > Compatibility card, the tab's catch-all, because the Execution tab is at its group limit; schema field `synt.orchestrator.enabled` in `synthesis-settings-ui`, scope user and managed, default off). Turning it on opens the confirmation with the `ENABLE_NOTICE` text verbatim; Cancel or Esc writes nothing; turning it off needs no confirmation. A managed value shows the switch locked with "set by the managed settings file" (the store's text for every managed key); a project value is ignored (the schema refuses it). Native Windows: locked with `WSL2_REFUSAL`. The description says it is experimental, uses the stub planner, and that workers use your provider and cost tokens. The migration is NOT done by the switch: the Super Agent tab asks separately.
- **Starting the orchestrator.** `link::synt_beside` resolves the app executable (symlinks and canonicalisation as before; inside `Synthesis.app` that is `Contents/MacOS`) and takes `synt` from that same folder, only if it is a regular file (never a symlink), owned by the current user, executable, in a folder owned by the user or root, and neither it nor the folder nor any folder up to the `.app` bundle is writable by group or others (unix). A root-owned install (an admin install of the app) is refused for self-starting `synt` ("owned by you"): reinstall the app as your user, or start `synt orchestrator --serve` yourself. When one exists but fails this, the Unreachable text says the `synt` next to the app is not owned by you or is writable by others and to reinstall. The only process started is that `synt orchestrator --serve` (`spawn_detached`); nothing else, no PATH search.
- **Packaging.** `scripts/package-desktop.mjs --synt <path>` (macOS) copies the CLI binary to `Synthesis.app/Contents/MacOS/synt` (0755), signs it ad hoc, then seals the bundle (ad hoc, covering it). Without `--synt` the package is as before and the script warns that Super Agent cannot self-start. Windows and Linux ignore `--synt` (warning): Windows refuses outcomes natively; Linux would put `synt` beside `synthesis-desktop` (TODO). `release.yml` does not pass `--synt` yet (follow-up: build `synt` for the macOS targets and pass it). Test: `node --test scripts/package-desktop.test.mjs`.

### Super Agent tab (step 1; formerly "Outcomes", renamed in S0)

Owner decision 2026-11-21 (the v3 mock ships into this tab; amends what follows, spec: [super-agent-s1.md](super-agent-s1.md) sections 5 and 6): the visual source of truth is the owner's mock `~/Vibe/synthesis-cli-ui/super-agent-v3/` (`index.html`, `DESIGN-NOTES.md`); its tokens come from `design/02-design-tokens` (the TUI view keeps its own palette). New code lives in `apps/desktop/src/superagent/` (`SuperAgentView`, mounted by `ui.rs` for `View::SuperAgent`; `OutcomesView` stays the data and link owner until phase E). Title bar: back/forward in the rail's top row, open frames as tabs, no breadcrumb. Home = command centre (Needs you, Running, Finished, conversation); Needs you is not a tab; recommended one-tap, batch apply and Undo wait for approvals-concept A1/A4. Terminal and Browser: a right sidebar (Details | Terminal | Browser, 280-640, default 340, own sessions only). New session opens its chat inside Super Agent (embedded `TuiView` chat in v1; never switches to the TUI view), cap 6 open session frames. Material: opaque by default; Liquid Glass only on macOS 27+ via GPUI `WindowBackgroundAppearance::Blurred` behind a runtime version gate; no `objc2` (ADR-010 vetting and owner approval needed); unverifiable on the macOS 15 dev host. Stacked tab tiles (D7) are dropped (`tab_tiles.rs` built, unmounted, may be removed).

Owner decision 2026-11-17 (mode normalisation, supersedes the next paragraph): the tab is **Super Agent**; there are only two modes, TUI and Super Agent, and the Conductor is the chat frame of Super Agent, not a mode ([super-agent.md](super-agent.md), [conductor.md](conductor.md)). S0 renamed the UI strings, tooltip, footer chip and shot name (`--view super-agent`); the layout below becomes the rail and the Goal/Decisions screens.

Owner decision 2026-11-17/18: the tab is **Super Agent** (not the Conductor, `conductor.md`); the TUI view shows only the badge (see "TUI view: outcomes (step 3)" below). Code: `apps/desktop/src/superagent/outcomes/` (`model.rs` state and keys with no window, `link.rs` the worker thread, `sample.rs`, `shot.rs`; the old three-column outcomes UI, its `Render` impl, form view and tests were deleted on 2026-11-25, only the data, link, form model, popup state and the enable dialog remain). It is a surface in the sense of ADR-021: it talks to the orchestrator only through `OutcomeClient` over `LocalSocket` (surface `superagent`), renders only `synthesis_view::outcomes` models, and `apps/desktop` does not depend on `synthesis-orchestrator` (test `deps_surfaces_do_not_import_orchestrator`).

- **States.** Off (`synt.orchestrator.enabled` false: a short explanation and the button "Turn on Super Agent..."), Windows native (`WSL2_REFUSAL`, no button), not ready (store not migrated: the button "Migrate the session store..."), unreachable or failed link (the error text, `r` retries), loading. Nothing connects at launch: the first time the tab is opened the worker checks the setting and platform, then connects. It starts the orchestrator only with a usable `synt` next to the app (below); otherwise it connects to a running one and tells the person to run `synt outcome list`.
- **Guided enable (owner request 2026-11-17, opt-in, default stays off).** Two separate explicit steps, each a dialog (`guide_view.rs`, state `model::Guide`) that shows the build's own `ENABLE_NOTICE` line for line (the text `synt outcome enable` prints; never reworded). (1) Off: "Turn on Super Agent..." (or Enter) only opens the dialog; Confirm writes `synt.orchestrator.enabled = true` to the USER settings file through the Settings store (`settings_view::model::write_orchestrator`: atomic, other keys and unknown keys kept, a managed value refuses, native Windows refuses) and the link checks again. (2) Not migrated: "Migrate the session store..." opens the same text with its own Confirm, which sends `Req::Enable` to the worker (`OutcomeClient::enable()`: backup, schema v5; a reply whose disclosure id or text is not this build's is refused and shown as an error, nothing is reported as enabled). The migration is never implicit: the worker serves `Enable` only while the store is not migrated and only after the confirm; afterwards it reconnects (starting the sibling `synt orchestrator --serve` if none runs). Dialog rules: nothing is focused when it opens (Enter alone does nothing), Tab goes Cancel then Confirm, Enter acts on the focused button only, a held Enter never acts, Esc and Cancel close without writing or sending, a second step while one is running is ignored, the consent is never stored (a new dialog starts unfocused again), errors are sanitised (`sanitize_for_display`). The shots: `--view super-agent --sample --screen off [--guide [--focus cancel|confirm]]`, `--screen notready --guide`.
- **Layout** (wireframe `synthesis-compare/mockups/super-agent.png`): left list (goal, state, needs-you badges, budget from `outcome.budget`), centre tabs Goal (goal and contract, with the Revise contract and Review and approve actions) | Decisions | History (events), right inspector Overview | Workers | Activity | Diff | Evidence from `InspectorContent` (Diff through `attempt.diff` of the newest attempt with a candidate commit; the sandbox of an attempt is shown "server-reported, not verified").
- **Decisions.** Every non-empty brief field in the server's order (`card_layout`, tested with `uncovered()`), the server's state and expiry, the revision and the whole brief hash the answer carries. Answers: the brief's alternatives, then Reject, Request evidence, Edit scope (the fixed answers of `Picker`; "Defer" of the wireframe is not in the shared model and is not offered). Nothing is preselected; choosing (arrows, 1-9 or a click) and sending (Enter or Send answer) are two steps; Enter does nothing for `ARM_MS` after a card appears and for a card that is not `pending`. A new revision or brief hash is a new card (cursor on nothing, armed again, a notice). The worker looks at the decision again before sending and sends the card's own revision and hash; the server checks both again. An answer needs no text input in step 1, so the dock's "empty input" rule is trivially met.
- **Refresh.** The worker attaches with `push:["decision"]`; a hint, a request or 20 s without one triggers a refetch. The UI thread never waits on a socket.
- **Keys.** Tab/Shift+Tab columns, arrows, Enter, Esc, 1-9, `[` `]` between cards, `r` refresh; the mouse does the same and nothing is mouse-only.
- **Shots.** `--shot out.png --view super-agent --sample [--size WxH] [--screen ready|off|windows|unreachable|notready] [--centre goal|decisions|history] [--inspector overview|workers|activity|diff|evidence] [--pane list|centre|inspector] [--outcome ID] [--card N] [--choose N]` (feature `shot`).
- **New outcome and Revise contract (step 2).** `n` or the list's button opens a form (`form.rs` state, `form_view.rs` drawing): goal, acceptance criteria, checks (verification commands), budget (no default), write scope, workspace (the app's folder) and the base commit, which the worker reads as `HEAD` of that folder (`synthesis_view::project::head_commit`, hardened git) and shows. Lists are one entry per line. The text becomes a `synthesis_core::outcome::Contract` (new: reversible capabilities only, every criterion backed by every check) and is checked by the core's `validate_contract`; its errors show inline and typed text is never cleared. Empty goal, criteria, checks, scope or budget are refused. `v` (or the Goal tab's button) opens the same form from the outcome's current contract and revision; what the form has no field for stays as it was (lines are matched to criteria and checks by their exact text: an unchanged line keeps its id and flags wherever it moves, a new or edited line is a new entry with the strict defaults, so deleting or reordering never shifts a manual or optional flag onto another line; the server's diff flags a removed criterion, a lost `mandatory` or `manual`, weaker trust and fewer checks as "weakens"). Create goes through `OutcomeClient::create_with_key` and revise through `revise_contract(id, expected_revision, contract, key)`. The idempotency key is made once per submit and reused for an identical retry after a lost reply (an edited request gets a new key; the key is dropped once the server answered). Neither approves anything: the form then shows the review (the server's `contract_diff` with the widening and lowered-bar warnings for a revision; the stored contract for a first version, which has nothing to compare with) and approves version and hash the server reported only from the Approve button, reached by Tab then Enter (the review starts with no button focused). A stale revision says the outcome changed and to reload, and keeps the text. Keys: Tab and Shift+Tab between fields and buttons, Enter acts on a button only, Esc closes without sending. The inputs are the project's `gpui_component` inputs. Before creating, the worker reads `HEAD` again: a base that moved stops the create and shows the new base for another confirmation. The workspace must be the repository's top folder (`rev-parse --show-toplevel`). `head_commit` needs no per-folder trust decision like `scan_lazy`: it runs only `rev-parse` (no program a repository config names), through the hardened git with a closed environment, on a folder the person typed on purpose; the orchestrator checks the commit again. A queued approval is shown as not approved yet. Known limits: a pending revision can be approved only from the review that follows its submit (an unapproved contract the server reports as current, which may be a later version made elsewhere, can be reviewed later with `a`; every version above 1 is read with the server's diff and cannot be approved without it); the form's text is lost when it is closed, and a form kept open after a stale revision still carries the old expected revision (close and reopen).

### TUI view: outcomes (step 3) -> Super Agent title bar and decision card (S0, done)

S0 (owner decisions 2026-11-17/18, `super-agent.md` sections 2.0, 5, 8) moved what #167 put in the TUI view into the Super Agent view. **The TUI view is back to its pre-#167 look and behaviour**: no centre tab "outcomes N", no Approvals panel, no decision popup, no `/panels approvals`, no Alt+0 / Alt+A (Alt+A is Super Agent's; this overrides `super-agent.md` section 7 item 3, which kept Alt+A in the TUI). `design_tests` geometry is unchanged. The TUI keeps only a badge.

- **Title bar** (`ui.rs`). Right side, in both modes and at the same pixels: the `TUI | Super Agent` icon group and the gear. The **badge** hangs on the Super Agent button (an overlay, nothing moves): the number of things waiting for the person = outcomes with decisions pending + sessions waiting for a tool permission (`OutcomesView::approval_rows`: `approvals::merge`, `Ages`, `decision_rows`; the TUI view only exposes `waiting_tools()`). It is 0 (no badge) unless the app is live, the gate said yes (`approvals::gate`: not native Windows, `synt.orchestrator.enabled`) and the link is Ready; the sample counts only when a shot asks. A click on the button or Cmd/Ctrl+2 opens Super Agent; a click on the badge also puts the oldest waiting decision in front (Alt+A). **Left side, only in the Super Agent view** (also while Settings is over it): three 26x22 buttons (hide/show the list column, back, forward) where the wireframe's old text tabs were, then a breadcrumb `Super Agent > <outcome goal>`.
- **History** (`superagent/outcomes/history.rs`, no window): back and forward walk the outcomes shown, like a browser (a new visit drops what was ahead; an outcome that is gone is skipped; buttons are disabled when there is nowhere to go). Places: orchestrator chat (S1), outcome, session (S2); S0 records and wires only outcome selections. Alt+Left / Alt+Right in the view (not while a form or disclosure is open: the inputs keep their word-jump). The rail button hides the list column; the state lives in the window's `OutcomesView`.
- **Super Agent permission modal.** Esc closes the modal of the front ask without deciding; it suppresses the modals of the whole queue until the front ask is decided from its card or leaves the queue (`asks::Queue::front_modal` looks at the front ask only).
- **Decision card** (`superagent/outcomes/popup.rs`, state only; the old drawing is deleted, the card is drawn by `superagent/home/card.rs`, from `tui_view/approvals_ui.rs`): `approvals::Popup`, `Ask`, `Ages`, `merge`, `next` unchanged. Docked at the bottom of the centre column on every centre tab except Decisions (that tab draws the same card in full), opens by itself for the selected outcome's pending card **without taking the keys** (the view keeps them), collapsed by default, same fail-closed rules (nothing preselected, choose then send, brief shown once per revision before Send when sections are hidden or the first field is cut, `ARM_MS` engagement guard, an answer in flight blocks the other surface, a new revision or different card clears the choice and re-arms). Focus model: Alt+A or a click gives the card its own GPUI focus; Esc or Alt+A gives it back; a second Esc 150-700 ms later or Later dismisses it; a click elsewhere, another tab or outcome, the window (de)activating, and a different card all give the keys back at once. Alt+A with no card up goes to the next waiting row: a decision shows its card; a session waiting for a tool permission opens in the TUI view (`OpenSession`), where it is answered. A held Alt+A does nothing. The hint line is one line so the answers never move under a click.
- **Focus mode shortcut (owner request 2026-11-24).** Alt+Shift+F (macOS key binding plus View > Focus Mode, `app_menu.rs`; `Shell::toggle_focus`) turns focus mode on or off in the view on screen. TUI view: `hidden.focus` (both side columns and their drawer buttons leave, `layout::frame`) and `/focus` (tools, thinking, approvals hidden) together; Super Agent: the rail leaves (the title row with back, forward and the rail button stays, its tabs start after them) and every hosted session gets `/focus` (`SuperAgentView::toggle_focus`, `ChatHost::transcript`). Off restores everything as it was (panel flags and the rail's collapsed state are not touched). Not saved to the settings (`/panels focus` still is), the scroll is not moved, Settings ignores it. Plain Alt+F is the composer's word-forward and types a letter on macOS, hence Shift. Not bound on Windows/Linux (the app menu keys are macOS-only); `/focus` and `/panels focus` work there. A session opened while the mode is on starts with its own flag off.
- **Key conflicts checked** (`driver.rs`, `ui.rs`): Alt+Left / Alt+Right are unused by the TUI driver (only the input widget's word jump uses them, and the history keys are Super Agent-only); Alt+A was unused (Alt is the "cmd" alias of Enter-answers and Alt+V pastes an image); Cmd/Ctrl+2: on Windows/Linux the TUI's own `intercept_keystrokes` takes Ctrl+2 (Diff tab) before the shell sees it while the TUI view is shown, so there only the title-bar button opens Super Agent from the TUI view (owner choice, `super-agent.md` Q5); Ctrl+T is the TUI's cycle-target key (not used in S0).
- **Shots** (feature `shot`): `--shot out.png --view super-agent --sample [--mode tui|super-agent] [--badge] [--tools N] [--rail-hidden] [--popup decision|decision-focus|decision-expanded]` plus the options of the Super Agent tab. Tests: `superagent/outcomes/popup.rs` (grep test that the TUI has no answer path), `superagent/outcomes/history.rs`, `ui.rs` (title-bar positions at 1400x900 and 1100x700, badge, buttons), `approvals.rs`, `tui_view/dialog.rs` (`waiting_tools`).

### Super Agent view (removed)

The first Super Agent view (phase 3) is gone; its tab is now the Super Agent tab (the Super Agent tab section above), a different design. What it built on `synthesis_view::agent`
(`AgentPanes`: sub-agents, commands, verification, browser calls and frames, changed files) is used by the TUI view's
tabs and its sub-agent transcript (the `* main / developer` switch under the prompt opens a transcript beside the chat).
Known gaps: browser events carry no image bytes (screenshots are the saved artifacts, no live stream); concurrent
engines share process-global state (`set_learned_skills`), which no longer matters with one session on screen.

## 6. Settings (backend: `crates/synthesis-settings-ui`)

**`synt.tui` is the desktop TUI tab's section, `synt.cli` the CLI's** (owner decision 2026-11-11). Both hold the same keys (`UiSettings`) and
are read and written separately, so the Settings popup never changes how the CLI looks and `/config` never changes the desktop. The
keys in the table below are `synt.tui.*`. `synt doctor` notes CLI-only keys still sitting under `synt.tui` and `SYNT_TUI_*` variables.

**What the design has.** `cli.html` has no settings form with these sections. USER & PROMPT, MEMORY,
EXECUTION, GUARDS, HOOKS, MCP, SKILLS and SUB-AGENTS are the status cards of the topology (`topology1`,
`topology2`); its only settings hook is the `synthesis-settings` message (theme, font, font size, opacity), which is
appearance and has no backend key (the desktop owns it). The sections below are the same titles, filled with the real keys.

**Crate.** Pure data, no UI dependency. Separate from `synthesis-settings` because it reuses the validators of
`synthesis-harness` (`AutoCompact`, `ToolSearchMode`, `ShellSettings`), and the harness depends on `synthesis-settings`.
- `SettingsSchema::new()`: `Field { key (dotted path), section, label, kind (Bool | Enum | Int{min,max} | Float{min,max} |
  Percent{min,max} (a slider) | List | Choices | Program | Editor (its own editor, `SettingsStore::commit`) | ReadOnly), default, help, scope (UserOnly | Layered | Tighten), restart, edit (Yes | Confirm(reason) | No(reason)) }`.
- `SettingsStore::open(&LoadContext, ProjectTrust, managed_path, --settings file)`: `entries` (value in force, `Origin`
  Default/User/Project/Local/Flag/Managed, the USER file's own value, and the layers that hold the key but may not set it, each
  with the reason), plus the loader's `diagnostics` and `errors`.
- `set(key, value)` / `set_confirmed` (for `Edit::Confirm` keys) / `unset(key)` write the USER `settings.json` only, with
  `synthesis_settings::edit_json_atomic` (temp file and rename, mode kept, 0600 when new, a file that cannot be parsed or a parent that
  is not an object is never overwritten, every other key and the key order stay). Checks, in order: known key, edit policy,
  managed lock (`SetError::Locked`), the kind (type, enum, range), a credential-shaped literal, then the loaders' own validators on the
  document about to be written. Errors name the key and never echo a refused secret. Returns the diagnostics after the write.
- MCP servers are not in the store: the desktop calls `synthesis_app::mcp_cfg` (the MCP section below), which uses the credential guards of `synt mcp add`.
- The CLI `/config` still writes `synt.cli` through `persist_user_ui(home, "cli", ..)`; switching it was not zero-risk (it writes the whole subtree and the
  CLI would gain a dependency on this crate). The desktop reads and writes `synt.tui` (the TUI tab's own section; same keys, `UiSettings`).

**Sections and keys.** Scope: `user file only` = project, local, `--settings` and managed copies are ignored (shown refused with that
reason); `layered` = user, `--settings`, managed, and project/local only with a trusted project; `may tighten` = an untrusted project may
also set it. Restart: a running session keeps the old value. Editable = the UI may write it (always to the user file).

| Key | Section | Scope | Restart | Editable from the UI |
|---|---|---|---|---|
| `synt.memory.enabled` | MEMORY | user file only | yes | yes |
| `synt.memory.reflection` | MEMORY | user file only | yes | yes, after confirm: this sends task digests to your model provider |
| `synt.memory.daily_budget_usd` | MEMORY | user file only | yes | yes |
| `synt.memory.disabled_workspaces` | MEMORY | user file only | yes | yes |
| `synt.images.retentionDays` | MEMORY | user file only | yes | yes |
| `synt.budget.max_turns` | EXECUTION | layered (project if trusted) | yes | yes |
| `synt.budget.max_tool_calls` | EXECUTION | layered (project if trusted) | yes | yes |
| `synt.budget.max_verify_attempts` | EXECUTION | layered (project if trusted) | yes | yes |
| `synt.verification.max_attempts` | EXECUTION | layered (project if trusted) | yes | yes |
| `synt.verification.inferred_only` | EXECUTION | layered (project if trusted) | yes | yes, after confirm: allow_passed lets inferred checks alone mark a task passed |
| `synt.verification.checks` | EXECUTION | layered (project if trusted) | yes | check editor; every save and removal asks |
| `synt.context.auto_compact` | EXECUTION | user file only | yes | yes |
| `synt.context.auto_compact_threshold` | EXECUTION | user file only | yes | yes |
| `synt.shell.user_commands_model_turn` | EXECUTION | user file only | yes | yes |
| `synt.shell.user_commands_unsandboxed` | EXECUTION | user file only | yes | yes, after confirm: this runs your `!` commands without the OS sandbox |
| `synt.modelInfo.fetch` | EXECUTION | user file only | yes | yes |
| `synt.compat.write_node_transcripts` | EXECUTION | layered (project if trusted) | yes | yes |
| `synt.browser.login_timeout_sec` | EXECUTION | user file only | yes | yes |
| `synt.browser.allow_unsandboxed`, `.allow_with_mcp` | EXECUTION | user file only | yes | yes, after confirm |
| `synt.browser.path` | EXECUTION | user file only | yes | absolute program path outside the workspace, after confirm; `SYNT_BROWSER_PATH` wins |
| `synt.browser.secrets` | EXECUTION | user file only | yes | login editor: pasted value (key store) or `{env:}` / `{file:}` reference, origins, field kind; asks |
| `synt.browser.profiles` | EXECUTION | user file only | yes | extra domains per profile; saving asks |
| `synt.browser.approved` | EXECUTION | user file only | yes | per login origin and per profile; adding asks |
| `synt.pricing` | EXECUTION | user file only | yes | price editor in Models & providers, after confirm |
| `env` | EXECUTION | layered (project if trusted) | yes | name / value editor; every change asks; secret-shaped names and PATH or loader values pointing into the workspace are refused; a managed variable is locked |
| `synt.orchestrator.{max_parallel_workers,max_attempts_per_work_item,max_cost_usd,attempt.*,worktree_retention_days,decision_expiry_hours,idle_exit_minutes,planner.*}` | EXECUTION | user and managed | yes | yes; every change and reset asks (also `max_turns`, `max_tokens`) |
| `synt.conductor.{model,max_cost_usd,session_max_cost_usd,max_sessions,confirm}` | EXECUTION | user and managed | yes | yes; every change and reset asks (`close` and `message_worker` are never offered) |
| `synt.notify.{kind,command,timeout_secs,network,include_text}` | EXECUTION | user and managed (managed replaces the block) | yes | one form, saved whole after confirm; turning off does not ask |
| `synt.worktree.{gitPath,submodules}` | EXECUTION | user and managed | yes | yes, after confirm; `gitPath` outside the workspace |
| `permissions.defaultMode` | GUARDS | layered (project may tighten) | yes | yes, after confirm: a mode other than default changes what runs without asking |
| `permissions.blockReadsOutsideWorkingDirectories` | GUARDS | user and managed | yes | yes, after confirm: turning this off lets the agent read outside the workspace |
| `permissions.allow` | GUARDS | layered (project if trusted) | yes | rule editor; adding asks and shows the exact rule |
| `permissions.deny` | GUARDS | layered (project may tighten) | yes | rule editor; removing asks |
| `permissions.ask` | GUARDS | layered (project may tighten) | yes | rule editor; removing asks |
| `permissions.additionalDirectories` | GUARDS | layered (project if trusted) | yes | folder list with the system picker; adding asks and shows the resolved path |
| `autoMode.{environment,allow,soft_deny,hard_deny,classifyAllShell,useAutoModeDuringPlan,model}` | GUARDS | user and managed (a managed `autoMode` object locks all seven) | yes | yes; every change asks |
| `hooks` | HOOKS | layered (project if trusted) | yes | hook editor; add, edit and remove ask with the exact command; other files' hooks are shown only |
| `disableAllHooks` | HOOKS | layered (project if trusted) | yes | yes, after confirm: this also switches off hooks you rely on as safeguards |
| `synt.mcp.toolSearch` | MCP | user file only | yes | yes |
| `synt.mcp.env_passthrough` | MCP | user file only | yes | list of variable names; adding asks |
| `synt.mcp.servers` | MCP | user file only | yes | `read_tools` / `write_tools` edited per server in the MCP editor; weakening asks; the other keys by hand |
| `enabledMcpjsonServers` | MCP | user and managed | yes | "Approve..." under Project servers (shows the exact definition, saved as `NAME@HASH`); remove to revoke |
| `enableAllProjectMcpServers` | MCP | layered (project if trusted) | yes | no: the engine does not read it |
| `disabledMcpjsonServers` | MCP | layered (project may tighten) | yes | yes; removing asks |
| `synt.peers.*` (20 keys) | SUB-AGENTS | user file only | yes | one control each; every widening change and every reset asks |
| `synt.tui.logo` | INTERFACE | user file only | no | yes |
| `synt.tui.show_thinking` | INTERFACE | user file only | no | yes |
| `synt.tui.verbose` | INTERFACE | user file only | no | yes |
| `synt.tui.diffs_expanded` | INTERFACE | user file only | no | yes |
| `synt.tui.queue_indicators` | INTERFACE | user file only | no | yes |
| `synt.tui.motion` | INTERFACE | user file only | no | yes |
| `synt.tui.opacity` | APPEARANCE | user file only | no | yes (slider 30 to 100 %, default 100) |
| `synt.tui.blur` | APPEARANCE | user file only | no | yes where the platform blurs (default off) |
| `synt.desktop.material` | APPEARANCE | user file only | yes (read when the app starts) | `opaque` (default) or `glass`; glass only on macOS 27+ (disabled with the reason elsewhere) and not under reduced transparency; Super Agent shell surfaces only |
| `synt.desktop.sessions.warn_at` | INTERFACE | user file only | yes (read when a session is started) | integer >= 1, default 6: starting a NEW session (Super Agent `+` / Cmd+T, TUI new session) with this many or more already open shows a non-blocking notice ("You have N sessions open; each keeps an engine running") and still starts it; never a limit (`synt.conductor.max_sessions` is the conductor's own cap, unchanged) |
| `synt.tui.mouse_capture` | INTERFACE | user file only | no | yes |
| `synt.tui.copy_on_select` | INTERFACE | user file only | no | yes |
| `synt.tui.panels.{session,mcp,tools,activity,status,tokens,topology,usage}` | INTERFACE | user file only | no | yes |

A managed file that sets a key locks it (`Locked`), except the lists every layer adds to (below). The remaining "no" key is
`enableAllProjectMcpServers`, which the engine does not read; `claude.readUserConfig` of `synt.json` is read by nothing and has a
note under Advanced instead of a switch.

**Editors** (`SettingsStore::question` / `commit`, `settings_view/editors_ui.rs`, `browser_ui.rs`). Hooks, required checks,
notifications, browser logins, profiles, pre-approvals and `env` are changed one entry at a time in the USER file: the change names
the entry as it was read (a changed one is refused), keeps unknown keys, and shows the exact text, one item a line, in a box that
must be read to its end before the confirm button works. Nothing invisible, no credential-shaped word. Hooks, notify arguments,
`env` PATH and loader values, `gitPath` and `browser.path` refuse files of the workspace (project root, session folder, additional
directories, links followed). Hook commands are checked as text: variables, substitutions and tools such as `npm` or `make` can
still reach project code, and the question says so. A pasted login value is saved as `browser/<name>` in the key store, bound to
the login's origins and field kind, only after the confirm (a second one for the unencrypted file); it is never shown. Removing a
login deletes its value and approvals; changing its origins needs the value again.

**MCP section** (`settings_view/mcp_ui.rs`, `synthesis_app::mcp_cfg`). Lists the user `synt.json` servers (turn on or off, edit,
remove with their saved keys), an editor (name, stdio / http / sse, program and one argument per line or URL, plain env or headers,
saved keys pasted into a masked field, read and write tool lists) and the project's servers with Approve / Revoke. Saving, turning on
and removing show the exact program and arguments or address (one item a line, environment and headers before arguments; a stdio
server also its sandbox settings) and wait for a second click that works only once the end was on screen. Editing keeps the keys the
editor does not show (tool filters, timeouts). Not offered in WSL mode. See
`settings-ui.md` slice 5 and `SECURITY.md`.

**Permissions section** (`SettingsStore::edit_list`). Lists that every layer adds to (`permissions.allow|deny|ask|additionalDirectories`,
`synt.secrets.deny`, the two `*McpjsonServers` lists) are edited one entry at a time in the USER file, applied to the file as it is at
the moment of writing: entries of project, local and managed files are shown under the list with their file and are never copied,
changed or removed, and a managed entry does not lock the person's own. A rule is checked by `Permissions::check_rule` (well formed;
a `*` in the tool name only for `mcp__server__*` and `browser_*` in allow rules; patterns only where the matcher reads them;
`domain:` for WebFetch; no invisible or control characters) and refused with that reason before any question. The question shows the
exact entry; adding an allow rule or folder (a folder is saved with links resolved), removing a deny, ask or secret-path entry, every
auto mode change and every reset of a permission or auto mode key ask first. A broad or tool-wide allow rule says so. A first entry
in an auto mode list is saved after `$defaults`, so the built-in list stays. `auto` and `bypassPermissions` are still never settable.
In WSL mode the section warns that the engine reads the file inside WSL.

**Models & providers section (custom providers).** Not a `settings.json` key: it edits `providers.<id>` of the USER `synt.json` (`synthesis_app::provider_cfg`, atomic `edit_json_atomic`, 0600 when new, `$schema` added to a new file, other keys, their order and the entry's unmanaged fields kept; the result must pass `validate_versioned_config` or nothing is written, and an unreadable file is shown and kept). Fields: name (a-z 0-9 - _ ., 40; `anthropic` and `openai` have their own cards, below), protocol, base URL (https; http only for localhost, 127.0.0.0/8, [::1]; no userinfo, query or fragment; a private, link-local or metadata IP gets a warning, not a refusal), models (id, display name, context, max output, effort levels), optional headers (Host, Authorization, Proxy-Authorization, Cookie, Content-Length, Transfer-Encoding, Connection, TE, Upgrade and duplicates are refused; values are references). **`synt.json` holds references only:** the key is pasted into a masked field (saved keys, below) or, under "Advanced: use a reference instead", it and every header value is an environment variable NAME (`UPPER_SNAKE`, 64 at most) or a file path, saved as `{env:NAME}` / `{file:path}`. `SYNT_*` names are free; any other name, and every file, needs a click-through that names the variable (or file) and the destination host, kept in memory only and asked again when either changes; variables of other tools (AWS_, GITHUB_, GH_, NPM_, SSH_, GOOGLE_, AZURE_, KUBE, DOCKER_ ...) are refused. A file path must be absolute, `~/` or `./`, without `..`, UNC or device paths, outside the secret stores (~/.ssh, ~/.aws, ~/.gnupg, ~/.config/gcloud, ~/.kube, ~/.docker) and system folders, and under the synt home only in `keys/`; an existing file must be a regular file of at most 4 KB. Text that looks like a key is refused and no error, warning or list repeats what was typed; a literal already in the file is never shown. The loader drops a referenced value that has a control character, and `SYNT_API_KEY` / `SYNT_AUTH_TOKEN` reach the implicit default provider (`anthropic`) only while it points at the vendor, `SYNT_BASE_URL` or no URL (an explicit `SYNT_PROVIDER` is the user's choice). Per provider: Test connection (shows what it sends and where, waits for a click unless every reference is `SYNT_*`; then the `synt models --refresh` call of `synthesis-providers` on a worker thread, 30 s bound; it shows the result only). Provider calls do NOT go through the `synthesis-egress` proxy (neither do `synt models --refresh` and the sessions' model calls): a provider's host is whatever the user typed, so the confirmation above is the guard. Prices are edited in the same section (below). In WSL mode the same form edits the engine's own `~/.synt/synt.json` (inside the distro) through the protocol calls `provider.list|draft|confirm|save|remove` (`engine_ops.rs`, validation and click-through are `provider_cfg`, run in the engine; the Windows file is never touched; a short-lived engine is started in the distro on first use, the first list is read on a worker thread). References are `{env:NAME}` (the engine's environment; `wsl.exe` loads no profile) or `{file:path}` (a distro path); the tab says so. Test connection is not offered there. There is no managed provider layer in the config today (the managed file is `settings.json` only), so nothing is shown as managed. Open item: a managed provider allowlist (which hosts and variables an organisation permits). New sessions pick the models up; an open session keeps what it loaded.

**Saved API keys** (`synthesis-secrets`, `settings_view/keys.rs`; `settings-ui.md` 3, ADR-011 amendment 1). The custom provider
form and the two built-in cards (Anthropic, OpenAI: key only, official address) take a pasted key in a masked field (copy and cut
disabled). Save stores it in the OS credential store (service `Synthesis`, account `<8 hex of the synt home>/provider/<id>/apiKey`)
and writes `"apiKey": "{secret:provider/<id>/apiKey}"` to `synt.json`. With no usable store a dialog asks before the key goes
unencrypted into `<synt home>/secrets/` (0600); the card then says "Saved unencrypted on this computer", and pasting the key again
once a store works moves it. `secrets.json` (0600) lists names, backend, last four characters (keys of 16+), time and binding, never a
value; the cards read only that. A key is bound to provider id, base URL and protocol: changing one asks for the key again, and the
engine refuses to save or use it otherwise. The eye shows the typed or saved value as a plain label for 20 s, and less when the
field or the window is left, another tab or view is opened or Settings closes (typed text is dropped on another tab or view,
and a store reply that arrives afterwards asks and shows nothing); there is no copy button. A saved key is read for this in the
app's own process; no engine method returns one, so in WSL mode only its last four characters show. Delete key removes the
stored value, the index row and the reference; Remove provider deletes its key too. "Save and test" saves and runs Test
connection. In WSL mode the same form calls the engine (`secret.set|delete`, stdio owner channel only; the form is checked before the
key replaces another) and the key lives in the distro.

**Header values, auth scheme, import** (`settings-ui.md` slices 2 and 3). The custom form has an `authHeader` select (Automatic /
Bearer / x-api-key) and a "Header with a secret value" name and masked value: one pasted secret per Save (key first, then the
header), saved header values show as dots with "Delete value" and are not part of the headers text. Changing the address of a
provider with saved header values needs them deleted and entered again. A provider whose key comes from `{env:}`, `{file:}` or
`auth.json` offers "Save into secure storage" (dialog with source and host, consent for the unencrypted file where there is no
store; the source is left alone); not offered in WSL mode. Removing a provider with saved values asks "Also delete its saved
key" (on by default; WSL always deletes). Not yet: "Delete all saved keys".

**Model choices** (`synthesis_app::model_cfg`, `settings_view/models_ui.rs`). Default and small model (free text or "Choose" from
the configured and cached model ids), max output tokens, aliases, fallback chain (at most 4, add / up / remove) and re-probe
minutes, profiles (written; the engine does not read them), written to the user `synt.json` through the loader's validator,
errors naming the field; and the `synt.pricing` rows of `settings.json` (confirmation first). A model held by `state.json`
wins over the default and can be cleared there. `SYNT_MODEL`, `SYNT_SMALL_MODEL` and `SYNT_DEFAULT_<ALIAS>_MODEL` are shown
when they override. Not offered in WSL mode.

**Design controls with no backend key** (shown read-only or not at all): the user name and task text (USER & PROMPT: session state);
model and effort (`synt.json` / `state.json`, `/model` `/effort`); safety, policy, sandbox and network toggles (GUARDS: `--sandbox` and
`--network` flags of the run); approval "granular" (only `permissions.defaultMode` and rules); proxy (standard `HTTP(S)_PROXY` variables);
per-skill on/off and planner/coder/reviewer toggles (SKILLS, SUB-AGENTS: files in `skills/` and `agents/`); per-event hook toggles
(pre-tool, post-tool, on-error, on-done: hooks are defined per event, only `disableAllHooks` exists); MEMORY learned/feedback counters
(data, not settings); EXECUTION tool-call, error and success counters (live status); theme and font (desktop appearance; opacity
and blur are `synt.tui.opacity` / `synt.tui.blur`).

**The popup** (`settings_view`). Cmd/Ctrl+`,`, the gear in the title bar and `/config` open it; Esc (the open confirmation first), the x
and a click on the backdrop close it. It is a centred panel over the TUI view (not a view of its own): at most 960 x 720, a
16 px margin to the window. A left list holds the sections (Models & providers, Permissions, Sandbox & network, Hooks, MCP,
Memory, Execution, Browser, Super Agent, Sessions & peers, Interface, Appearance, Instructions & skills, Advanced; `nav.rs`;
the list is one focus stop, Up/Down or Cmd/Ctrl+`[` `]` step through it); Notifications sits after Sessions & peers. A search shows
the matching rows and editors of every section. Advanced has "Open settings.json" / "Open synt.json" (a missing file is started
empty) and "Reveal folder" (optional; the files are read again when the window is focused; "Open" is only for plain,
non-executable `.md` / `.json` files that are not links, else the file is revealed), the doctor checks with "Run again",
and the WSL rows. Each row shows the value, where it comes from
(default / user / project / local / flag / managed), its default, a reset link (removes the key from the USER file), the validation
error of a refused edit, and when it applies: `applies now` (panels, thinking, verbose rows, motion, opacity, blur), `applies to the next
session` with a banner and a working **Restart session** button (a fresh session in the same folder, which reads the files again), or
`CLI only` (logo, expanded diffs, queue lines, mouse capture, copy on select: the desktop view has nothing to apply). Keys that
widen what the agent may do ask first; secret fields are only in Models & providers, MCP and Browser (ADR-011 amendment 1). Every write goes through
`SettingsStore` (atomic, USER `settings.json`, every other key kept). While the popup is open the TUI view is not `shown`, so it never
answers a pending approval (the title bar keeps the red "approval needed", a click on it returns to the TUI view).

**Window opacity and blur.** `synt.tui.opacity` (whole percent, 30 to 100, default 100; under 30 the window is too faint to read, so
the loader and the slider refuse it) and `synt.tui.blur` (default off). Opacity scales the alpha of the window's background fills
only (`theme::fill`: the shell, the title bar, the TUI view, the panels; owner decision 2026-11-25: the Super Agent view follows the same opacity and blur, its shell and panel fills use `tokens::window_fill`; glass material keeps its own tint). A view that paints its own ground (TUI) is never stacked on the shell's ground, also under the Settings popup, so the title bar and the body show one alpha; text, borders and the Settings popup stay opaque. The window
asks GPUI for `Opaque` at 100 %, else `Blurred` (blur on and supported) or `Transparent` (`WindowBackgroundAppearance`, set at open
and on every change). Blur: macOS (NSVisualEffectView) and Windows (acrylic) support it; on Linux GPUI blurs only on some Wayland
compositors and never on X11, so the control is disabled there with that reason. Blur shows only under 100 % opacity. Dragging the
slider previews at once; the file is written when the thumb is released. Only a real window shows the result (headless shots draw no
desktop behind the window).

## 7. Project trust (desktop)

- Launch flag `--trust-project` still works. Without it a folder is untrusted: project settings, MCP servers, agents, skills, hooks and memory stay inert and no git runs.
- Opening the Files tab in an untrusted folder raises the Trust dialog in the dock: it shows the canonical ROOT that would be trusted (the nearest folder with `.git` or `.synt`, which can be above the current folder; said so when it differs), what trust enables and risks, and offers Not now (default, Esc), Trust this folder (remember), Trust for this session only and, only for a real project parent, Trust parent folder (all its subfolders, remembered). A filesystem or drive root, the home folder (or a parent of it) and the config folder are refused for both. Arming delay and "engaged" rules are those of approvals.
- Accepting restarts the same session (conversation reloaded from the store, `--approve-mcp` of the launch dropped, grants and mode reset); a failed trusted restart continues untrusted.
- Remembered trust (owner decision 2026-11-09, hardened after the round-3 review) lives in the USER session store, `synt.db`, table `trusted_roots` (root, scope `folder|parent|child`, date, manifest, MAC), created lazily outside the versioned migrations so `user_version` does not move and older binaries still open the store. It is read at every engine start (resumed sessions of the folder included), never from a project file and never settable by a model, peer or tool output.
  - **Integrity:** anything that can run a shell as the user can write the database, so each row carries HMAC-SHA256(key, root|scope|date|manifest). The key is 32 random bytes in `<SYNT_HOME>/run/trust.key` (0600, `O_EXCL`, never a link, never printed; `run/` is in `synthesis_state_paths` and the permission deny list, and `*.key` is a secret path). Rows whose MAC fails are ignored and counted (`/trust`: "unverified rows ignored: N"). A missing key is made only when no row exists; if rows exist without it they are invalid and dropped by the next grant. `synt.db-journal` is in the protected state paths too.
  - **Sandbox gate:** remembered trust is honoured only while the sandbox is `enforce` (the default; `best-effort` and `off` can run a command unconfined, which could have written the store). `/trust` and a start-up notice say so; session-only trust and `--trust-project` are unaffected. The desktop never starts in `bypassPermissions` (the engine forces `default`).
  - **Scope:** a folder grant covers exactly that root; a parent grant covers it and what lies inside (components compared, case-sensitive, project path resolved with `dunce` first). Records are skipped when their root is empty, relative, a filesystem or drive root, `$HOME` or an ancestor, the config folder; a parent grant is also refused (and not offered) for temp folders, `~/Downloads|Desktop|Documents`, world-writable and root-owned system folders. At most 200 rows, roots up to 4096 bytes.
  - **Changed configuration (stricter than VS Code):** the row keeps a manifest (SHA-256 per file). It covers: `.synt/settings.json`, `.synt/settings.local.json`, `.synt/config.json` and `.mcp.json` of the project root and (as `cwd/...`) of the session's folder when that is another one; `AGENTS.md`, `CLAUDE.md`, `.claude/CLAUDE.md`, `.synt/AGENTS.md` and `CLAUDE.local.md` of every folder from the root down to the session's folder, and what they `@import` inside the project (4 hops); every file under `.synt/agents|skills|commands|rules` and `.claude/rules`; and the in-project files that hooks and MCP servers name as `command` or `args`. The code those scripts run in turn is NOT covered (the dialog says so). Hashing streams (depth 8, at most 500 files, 8 MiB each, 64 MiB in all). A link is followed when its target is inside the project and the target's CONTENT is hashed (a linked directory is walked); a link that leaves the project, or any cap exceeded, refuses trust-by-fingerprint. If the manifest no longer matches, remembered trust is NOT honoured: the project starts untrusted with a notice naming the changed files, and the Files tab asks again listing them; trusting again records the new manifest. The set is a hand-kept list (`CONFIG_FILES`, `CONFIG_DIRS`, `INSTRUCTION_NAMES` in `trust.rs`, one test file per kind): it is not derived from the loaders, so a new project-config kind must be added there. A parent grant records each child project's manifest at its first start (scope `child`, an internal row removed with its parent) and checks it afterwards.
  - **A remembered trust applies the project's DATA only (owner decision, round 7; deliberately narrower than VS Code):** a trust that comes from the store (and the run that follows "Trust this folder (remember)") enables the file explorer's git listing and the project's agents, skills, memory and instruction files. The project's settings and provider config load with the UNTRUSTED filter (`Common::project_exec_inert`; `prepare` loads both with `ProjectTrust::Untrusted`): no hooks, no MCP servers, no permission allow rules, `defaultMode`, `additionalDirectories`, `env`, verification checks, or provider URLs, keys and headers, and `disableAllHooks` cannot switch off the user's own hooks (project deny/ask rules, which only narrow, still apply). "Allow always" is not persisted into the project. Everything that widens permissions, sets env, changes providers or runs commands needs "Trust for this session only" or `--trust-project` in THIS run. A notice at every start says when project settings were present but ignored and lists what was left out (hooks, allow rules, additionalDirectories, defaultMode, env, verification checks, provider/config, MCP servers). The integrity gate stays sound without parsing commands: the manifest hashes declarative configuration for change detection; the script content it also hashes is best effort only (words of hook/MCP `command`/`args`, `$SYNT_PROJECT_DIR`/`$CLAUDE_PROJECT_DIR` expanded; shell operators, `--opt=path`, directories and what a script runs in turn are not followed; more than 2000 words, a word over 4096 bytes, or a link that dangles or leaves the project make the manifest unfit, so no remember is offered).
  - **Checked around the load:** the approved manifest (the stored one, or the one taken at the answer for a session-only trust) is compared (1) before the restarted engine reads any project file, (2) again before the worktree and anything else a project's files could cause (`Native::pre_start`, called by `prepare`), and (3) once more before any hook runs (`StartOpts::verify`, after `prepare`, before `session_hook`). A change in between aborts that start, which is repeated untrusted with the changed files in a notice (check (2) precedes the loading of agents, skills and memory, which are content only, never executed); a test shows no hook or MCP server ran when it failed at (1) or (2) and no hook at (3). Limit: a point-in-time check, not a hash of the bytes the loaders read, so a file changed after check (2) is not caught (it only matters for a trust of this run, which the person has just granted). A session that could not be fingerprinted runs without change detection, and the dialog says so before it is chosen.
  - **Walk limits:** every entry's real path, whether it or a folder on the way is a link, must stay inside the project; at most 5000 entries are visited and a directory is walked once (a web of links costs visits, so it ends as too big); files are opened without blocking and checked on the open handle (a FIFO swapped in cannot hang it).
  - **Git in the file explorer** (after trust) is the hardened read-only `git` of `synthesis-view::project`: absolute exe, closed environment (`GIT_CONFIG_NOSYSTEM`, `GIT_PAGER=cat`, no askpass, no API keys), `core.fsmonitor`, `core.hooksPath`, `core.pager`, `core.sshCommand`, `core.askPass`, `credential.helper`, `diff.external` and every `filter.*` driver neutralised with `-c`, `protocol.allow=never`, bounded output and a wall-clock limit with a process-group kill.
  - **Git status and diff in the file explorer (slice 3).** Code: `tui_view/explorer_git.rs` (window side) and `synthesis-view/src/project/filediff.rs` (git side, the same hardened wrapper). Badges: `M` and `R` amber, `A` and untracked `?` green, `D` and conflicted `U` red (palette tokens `WARN`, `SUCCESS`, `ERROR`), ignored entries dimmed, a folder holding changes shows one dot in the colour of the strongest change inside (U, D, M, R, A, ?). Selecting a changed file shows its diff against HEAD (untracked: all added) with a file/diff switch above the viewer; Refresh reads the badges and the diff again. Threat model (the repository is untrusted data): the diff runs `git --literal-pathspecs diff --no-color --no-ext-diff --no-textconv --ignore-submodules=all --no-renames HEAD -- <path>` through the wrapper above (closed environment without `GIT_*` from the process, `core.fsmonitor`, hooks, pager, `diff.external`, every `filter.*` driver off, no shell, 1 MiB output bound, 5 s limit with a process-group kill, background task); the path is checked before git sees it (no absolute path or drive, `..`, `.git`, NUL, backslash or control character); a `.git` that is a link, or a `gitdir:` file naming a folder outside the project that is not a linked work tree's own (its `gitdir` file must point back at that `.git` file), is not a repository: git is not run and a notice row says so; a secret file (`is_secret_shaped`) keeps its badge but its diff and content are never read ("hidden: secret file"), and a diff whose lines change under `toolview::redact_text` is withheld whole ("hidden: the diff holds what looks like a secret"); none of this is sent to an engine or a model. Only a trusted folder runs git (as before); a diff is capped at 2000 lines. Tests: `filediff.rs` (a repository with fsmonitor, pager, hooksPath, `diff.external`, textconv, clean/smudge filters and an alias writes no marker file; `.git` pointing outside; secret file and secret-shaped diff; path rejection; output cap) and `explorer_git.rs` (badge colours, folder aggregate). Review fixes: before any git call the folder must pass `rev-parse --is-inside-work-tree` = `true` and `--show-toplevel` must be the project or an enclosing repository, and a `core.worktree` in the config refuses git altogether (status and diff would read files elsewhere); a git directory in the project with `commondir` or object alternates leading outside is refused (a linked work tree is accepted only in git's own `<common>/worktrees/<name>` layout with the back pointer); secrets use `is_secret_shaped_in` (also data files under `secrets/`, `.terraform/`, `.kube/`, `.azure/`), for the preview of an untracked file too; paths with `:`, a trailing dot or space, `.git` in any case or as `GIT~1` are refused. Accepted residual: the checks and the git call are not atomic (a TOCTOU window in which a process with write access to the folder can swap `.git` or the config between them); closing it needs a handle-based git directory, not planned. A repository using `core.worktree` (submodule-style) or object alternates outside the folder gets no badges and a notice row. WSL mode: the badges come with the engine's tree (`fs.list` carries the letters and the changed paths); the per-file diff is not available there yet (the window does not call `fs.git_diff`, which returns the whole bounded diff), the viewer says so; nothing runs from the host against `\\wsl$`.
  - **Source Control and the change gutter in the file explorer (owner request 2026-11-25; the first write path to the user's repository).** Not in `cli.html`: an owner-requested addition, the measured TUI layout is untouched (the tree column now has two collapsible sections with chevron headers, `FILES` open and `SOURCE CONTROL` collapsed by default; Super Agent's Files pane is the same code, so it has both). Code: `tui_view/scm_view.rs` (window), `synthesis-view/src/project/scm.rs` (git, the only writer) and `project/gutter.rs` (pure diff reading). The section shows the branch (or `detached at <sha>`, or `<branch> (no commits yet)`), `Staged Changes` and `Changes` with counts and a letter per file (M, A, D, R, U untracked, `!` conflicted), a click opens that file's diff in the viewer's diff mode (against HEAD, as for a changed file in the tree), per-file `+` / `-` icon buttons with tooltips, Stage all, a one-line message box and a Commit button (disabled with nothing staged or an empty message; tooltip "git hooks are not run"). After an action the lists, the tree and the open diff are read again and git's error text is shown in a note (control characters out, secret shapes masked by `redact_text`, 300 characters). Out of scope and absent: push, pull, fetch, discard, reset, checkout, branches. Gutter: the file viewer draws a bar beside the line number (green added, blue edited = a change block with removed and added lines, red line where lines were removed, also at the end of the file), the viewer's diff mode and the session Diff tab (`panes::diff_grid`) draw the same colours, an edited pair blue on both its removed and added lines; computed from the diff the viewer already reads (`git diff HEAD`, untracked = all added), no extra git call. Security design: every call is the hardened `Git` (no fsmonitor, external diff, textconv, pager, ssh or credential programs, `GIT_TERMINAL_PROMPT=0`, closed environment, `--literal-pathspecs`, paths after `--`, no shell, cwd = the workspace, background task, 30 s limit with a process-group kill) behind the same trust, `.git`, work tree and `filter.*` checks as the diff; `core.hooksPath` points at nothing and commit also passes `--no-verify`, so no hook runs (tests: a repository with pre-commit, commit-msg, prepare-commit-msg and post-commit hooks that write a marker, also with `core.hooksPath` set in its config); a secret-shaped path (`is_secret_shaped_in` and the real path of a link) is listed by name, never staged, never read, "Stage all" skips it and says how many; a path is refused unless `safe_rel` passes and its folder and, for a link, its target resolve inside the project; the state is read again at the click and a path no longer in the listed state is not touched; the message is stripped of control characters, capped at 4 KiB and REFUSED when it changes under `redact_text`; the commit gate reads the index itself (`git diff --cached --name-status -z --no-renames`, no cap) and refuses when a staged path (not a deletion) is secret-shaped, when the answer was cut, or when a staged path could not be checked (odd characters), saying how many; after the commit `git diff-tree` is read and a secret-shaped path that got in anyway (the index changed between the gate and git reading it: accepted residual window, the commit is never undone automatically) is shown in a loud note with `git reset --soft HEAD~1`; conflicted files are not staged by the app; a timeout says a stale `.git/index.lock` may need removing by hand (never deleted by the app); Enter in the message box does not commit (the input does not expose an open IME composition), the button does; the author is the user's git config only (`user.useConfigOnly=true`, git's own message when missing); a signing program (`gpg.*program`/`*command`) set in the repository's own config refuses the commit (it would run a program of the repository), signing configured by the user runs as the user set it and a failure is shown, never switched off; no terminal prompt (GPG pinentry that needs a display or tty fails and says so). Not available in WSL mode (the window does not run git against `\\wsl$`). Tests: `scm.rs` (temp repositories: stage, unstage, commit, hooks, hostile config, signing program, secrets, outside paths and links, stale path, message, no identity, detached HEAD, empty repository), `gutter.rs` (added, edited, removed, deletion at the end, new file, header-like content).
  - If the restart after "remember" fails, the rows that answer wrote are removed.
- `/trust` lists the remembered folders (date, fingerprint state); `/trust revoke <n|path>` confirms in the dock (Keep is the default); Settings > Guards lists them with a Revoke button. Revoking takes effect at the next engine start.

## 8. Engine over stdio (`synt engine --stdio`, INTERNAL)

Hidden subcommand, not a public interface: it exists so the desktop app can drive an engine that runs somewhere else (WSL2 on Windows, increment PR2) through a child process. It takes the same flags as `synt run`'s `Common` (`--model`, `--provider`, `--sandbox`, `--trust-project`, ...) and the process environment as every other command. Code: `crates/synthesis-app/src/{proto,engine_server,host,asks}.rs` (protocol, server, the session host shared with the desktop window, the approval/question dialogs), client `apps/desktop/src/remote.rs`, `Engine::start_remote`.

**Transport.** stdin/stdout, one JSON object per line, UTF-8, `\n` (a `\r` before it is dropped). stdout carries protocol lines only; diagnostics go to stderr, printable and short. A line over 8 MiB is a broken stream: the engine ends the session, the client kills the child. stdin EOF ends the session like `close` (hooks, stored usage, MCP, worktree; the engine kills its own process groups as in every session).

**Engine to client.**
- First line `{"msg":"hello","version":"<synt version>","protocol":4}`. The match is exact on both fields (protocol 4 adds the outcome methods of ADR-021, all refused unless `synt.orchestrator.enabled`; nothing else changed); the client refuses and kills the engine on any difference (no negotiation: install the matching version). `pgid` is not sent yet.
- Event lines: the ordinary `Envelope` of events.md (`v`, `seq`, `session_id`, ..., `type`, `payload`); they have no `msg` key.
- `{"msg":"result","id":N,"ok":{...}}` or `{"msg":"result","id":N,"error":"text"}`, the answer to request N.
- `{"msg":"ask.approval","id","agent_id","tool","input","dialog","prompt","reason","origin","suggestions":[...]}`: a permission ask. `suggestions` are `{"kind":"rules","behavior","rules":[{"tool","content"}]}` or `{"kind":"mode","mode"}`; bypassPermissions is never offered or accepted.
- `{"msg":"ask.input","id","req":<NeedsUser>}`: a plan or question dialog.
- `{"msg":"withdraw","id"}`: the ask is gone (answered, cancelled, expired).
- `{"msg":"task_done","error":null|"text"}`: the task started by `send` ended.
- `{"msg":"notice","text"}`: something to show (an event over the line limit was dropped on the engine side).
- `{"msg":"restarted"}`: the session was ended for a restart the client asked for (`trust.set`, `model.set`, `session.*`, `workspace.close` of the own folder); the lines after it belong to the new session. The client drops the old session's trailing events and treats a `restarted` it did not ask for as a hostile engine.
- `{"msg":"compacted","error":null|"text"}`: a `compact` that ran between tasks ended.
Asks are answered by a person only: nothing on either side answers one; an ask nobody can answer is denied (cancel withdraws it).

**Client to engine.** `{"id":N,"method":"...","params":{...}}`; `id` is a number the client chooses; unit methods carry no `params`. A line that does not parse is refused (an error result when it has a numeric `id`, else a note on stderr) and the engine keeps serving.

| method | params | result `ok` |
|---|---|---|
| `start` | `{cwd, resume?, model?}`: an absolute folder path on the engine's own OS, once per process; `resume` is a stored session id of THIS folder (checked), `model` a `provider/model` | `{sid,mode,label,models,effort_tiers,context_window,notices,cwd,root,stale_model,trusted}` (`trusted`: the engine's own verdict, see Trust) |
| `send` | `{text}`: starts a task (`task_done` follows; an error result: one is running, or not started) | `{}` |
| `answer` | `{id,choice}`: `once` \| `always` \| `deny` for an `ask.approval` | `{accepted}` (false: no such ask waiting) |
| `answer_input` | `{id,reply}`: `{"answers":<json>}`, `{"plan":{"approved","message","mode"}}` or `null` | `{accepted}` |
| `set_mode` | `{mode}`: any mode except bypassPermissions | `{mode}` |
| `cancel` | none | `{}` |
| `close` (alias `shutdown`) | none; the engine ends the session, answers `{worktree}`, and exits | `{worktree}` |

Store-backed and trust methods (PR3a; protocol 2). The engine owns the store, the trust rows and their MAC key (all on its own machine: in WSL, the distro's `~/.synt`); the client sends ids and the person's choice, never a path, a fingerprint or a flag. Every parameter is validated in `engine_methods.rs` (ids `[A-Za-z0-9-]` up to 64, keys and titles bounded and printable, models up to 200 characters not starting with `-`, instructions up to 8 KiB, `tz_min` within a day); a request that does not parse but has a numeric `id` is answered with an error (no timeout to wait out); errors are fixed texts (the detail goes to stderr, no path of the machine travels); every answer is bounded (200 workspaces, 200 sessions each, a preview of at most 4 MiB and 50 000 events: the newest, with `truncated`); the store-backed methods are limited to 50 requests per second (`too many requests`).

| method | params | result `ok` |
|---|---|---|
| `workspaces.list` | none | `{workspaces:[{root,key,label,sessions:[{id,title,status,updated_at,mtime,is_live}],available,changes}],truncated}`; `key` is the engine's workspace key, only ever compared |
| `sessions.list` | `{workspace: key}` | `{sessions}` (unknown key: error) |
| `session.preview` | `{id}` | `{events:[Envelope],truncated}`: the stored conversation, read-only |
| `usage.summary` | `{tz_min}` | `{days:[HistoryDay]}` |
| `session.rename` | `{id,title}`: only the engine's own session | `{title}` |
| `session.new` | none | the start report of a fresh session in the same folder |
| `session.resume` | `{id}`: a stored session of the same folder (checked before anything is ended) | the start report |
| `session.close` | `{id}`: only the engine's own; hides it, then a fresh session | the start report |
| `workspace.close` | `{workspace: key}`: hides every session of it that no other process holds; the own folder also continues in a fresh session | `{closed,held,failed}` (own folder: the start report plus `closed_report`) |
| `model.set` | `{model}` | the start report |
| `trust.state` | none | what the Trust dialog and `/trust` show (see Trust) |
| `trust.set` | `{mode: session\|remember\|parent\|deny}` | the start report of the restarted session; `deny` changes nothing: `{trusted,restarted:false}` |
| `trust.revoke` | `{root}`: a root `trust.state` listed (or this process's own grant) | `{revoked,session_grant_ended}` |
| `compact` | `{instructions?}` | `{started}` (false: between tasks, `compacted` follows) |
| `clear` | none | `{}` |

**Out of band.** A reader thread answers `cancel`, `answer` and `answer_input` at once; every other request is queued (64) for the worker and a full queue is refused (`too many requests`), so a slow store call never delays a cancel or an answer. `start` is one-shot: a second one is refused whatever happened to the session. A `cancel` that reaches the reader while its `send` still waits in the queue is applied to that send when the worker starts it (not to sends queued after the cancel). The methods work under `--host desktop` (the desktop's launch) and under the governed headless defaults (a worktree per session, the cost cap): a restart builds the next session with the same limits and `synt stop` governance, so each session has its own stop watcher (the ended session's runtime takes its watcher with it, and a stop of the old id does nothing to the new session), its own `gate-baseline.json` under `sessions/<id>/`, and a resumed session continues its event hash chain; `session.resume` accepts a session of a worktree when the repository it was made from is the engine's folder. A `send` during a `compact` is refused (`refused: busy`): the compaction replaces the history it copied. In the engine the refused/fatal distinction is a typed error decided where the error is made (the wire text is unchanged).

A restart (`trust.set`, `model.set`, `session.new|resume|close`, `workspace.close` of the own folder) is refused while a task runs, a dialog waits or a compaction runs, and at most once a second (the error starts with `refused: `, and means nothing was ended); it ends the session like `close` (hooks, usage), writes `restarted`, then starts the next. If the next session cannot start, the engine resumes the previous one and says why in `notices` (a trusted restart that fails continues untrusted, and the trust rows written for it are put back); only if that fails too is there no session: the error starts with `fatal: ` and the engine exits. An error of a restart request that starts with neither prefix, a timeout or a dead process make the client drop (kill) the engine: only a marked refusal keeps a session. A rollback that failed because the trusted configuration changed (`trust-changed`), and the rollback of a `trust.set`, start UNTRUSTED (no grant, no remembered lookup) and the notice says so; `session.close` and `workspace.close` hide sessions only after the new session runs; a restart that changed the permission mode says so. The client drops every line of the ending session (events, task ends, asks, notices) between the request and `restarted`. One folder per process: another folder, or a session of another folder, is a new process (`start` with `cwd` and `resume`). A remote `Engine` never touches the host's store (`synthesis_home` is empty in remote mode, and the commands that would use it are guarded): files, images, rewind, clean, memory and settings go over protocol 3 (next paragraph).

**Files, images, rewind, clean, memory and settings (PR3b; protocol 3).** The handshake is exact, so a protocol 2 client and a protocol 3 engine refuse each other cleanly (install the matching version). Everything below runs IN the engine, on its own machine; paths in answers are display text for the client and are never opened by it (the Windows host reads nothing of a WSL folder). Code: `crates/synthesis-app/src/{engine_fs,engine_ops}.rs`, client `remote.rs`. Parameters are validated in the engine (a path is relative with plain components only: no `..`, no `.`, no absolute, drive or root, no control characters, nothing in `.git`, at most 1 KiB); errors are fixed texts or the engine's own text with its folders (as given and as the system resolves them; also in a clean result's `failed` and `backup`) replaced by `<folder>` and made printable; every answer is bounded; `fs.list` (first page), `fs.git_*` and `doctor.summary` and `clean.plan` are limited to one per 250 ms (`too many requests`); the rest share the 50 per second limit. A call before `start` is refused.

| method | params | result `ok` |
|---|---|---|
| `fs.list` | `{dir?, offset?}`: `dir` "" is the folder itself (its first page runs git and starts the scan); every `dir` is read from the disk at offset 0 (lazy: a folder is read when the client opens it); the following pages come from that read (the engine keeps the last 4 folders) | `{rows:[[depth,name,dir,status,link,false,0,false,ignored]],total,next,odd,partial,truncated,notes,note,trusted}`, plus `changes:[[path,letter]]` (at most 5000) on the first page of ""; 5000 rows a page and `next` until every entry is sent; the three constants keep the places an older client reads; `ignored` is additive. git (hardened wrapper, `status --ignored`) only when the engine trusts the folder, else the disk alone; the folder is read from a directory handle with one NOFOLLOW `openat` per component on unix; a link on the way to `dir` is refused (`no such folder`); no protocol bump (the handshake is exact on version and protocol, and the shape only grew) | Listing shows the NAMES of secret files (`.env`, keys) that git does not ignore: `fs.read` still refuses their content; ignored secret-shaped and denied entries are not listed. The client asks for every page (waiting out the rate limit) and, the engine being untrusted, refuses a page of more than 5000 rows, drops a name over 1024 bytes, takes 1 MiB of changed paths, and gives up above 2 000 000 entries or 64 MiB of names in one folder, or after 120 s of pages; it has no search by name in WSL mode. Against an older engine: it still hides ignored entries and stops at 200 000 per folder; its extra rows are ignored. |
| `fs.read` | `{path}` | `{lines,size,cut}`: at most 256 KB and 2000 lines, made printable; refused: outside the folder (real paths compared with `PathPolicy`), a link that leaves it, `.git` or a secret file by the name given AND by where the file really is (a link inside the project to `.git/config` or `.env` is refused), not a regular file, a file with other hard links, a file on a filesystem that cannot count hard links (`fstatfs` type 9p, CIFS/SMB, FUSE: a Windows drive in WSL2 is 9p; ext4, xfs, btrfs, tmpfs, overlayfs and NFS are fine, so a Linux project is never refused by its path), binary. The file is opened by its canonical relative path beneath a handle of the folder with no link followed (Linux: `openat2` with `RESOLVE_BENEATH|RESOLVE_NO_SYMLINKS|RESOLVE_NO_MAGICLINKS` through rustix, `O_NONBLOCK|O_NOCTTY`, so a parent or the file swapped for a link meanwhile is refused, a pipe never blocks and nothing becomes a terminal; macOS and other unix: cap-std). It must be the very file that was looked at with `lstat` before the open (device and inode), and on Linux the path of the open descriptor (`/proc/self/fd/N`) goes through the `.git`/secret checks once more; a kernel without `openat2` (before 5.6) refuses every preview. An engine on Windows serves no previews at all. On macOS and other non-Linux unix the open is cap-std and the `lstat`/`fstat` identity and link-count checks apply, but there is NO file-system type refusal and NO descriptor-path readback: both need an `unsafe` libc call (`fstatfs`/`F_GETPATH`), which this codebase forbids. The engine is meant to run in Linux (WSL2). A file name with control or bidi characters is listed escaped and so cannot be read (the escaped name is not a file) |
| `fs.git_status`, `fs.git_diff` | none | `{files:[[path,letter]]}`, `{diff,stats,truncated,note}`; only through the engine's git wrapper (no filters, textconv, fsmonitor, hooks, pager or network) and only when trusted (else `the folder is not trusted: git is not run here`) |
| `image.put` | `{upload?,seq,mime?,size?,data,last}`: base64 chunks of at most 512 K characters; the first names `mime` (png, jpeg, gif, webp) and `size` (at most 5 MB) | `{upload}` then, for the last chunk, `{id,bytes}`; the bytes are sniffed and must be the declared type, and the width and height read from the header must be at most 8000 pixels a side and 40 megapixels (a truncated or malformed header is refused; the dimensions come from the header ONLY, the pixel data is not decoded or checked against them: the cap bounds what is sent to the model, not what a decoder would do); one upload at a time, idle 60 s drops it, a wrong sequence or id ends it; at most 5 images and 6 MB waiting |
| `image.drop` | `{id}` | `{}` |
| `send` | `{text, images?:[id]}` | ids the engine issued, each once; an unknown id refuses the send. An attached image is untrusted pixels: for that task and every later one whose history still carries an image block (until a compaction drops it; the harness also keeps a session-wide bit that outlives such a compaction and is cleared only by a person's answer to a question, and a person's answer never clears the taint while an image block is still in the conversation; the bit is not stored, so a restart of the session recomputes it from the history only), in auto mode, actions with an external effect are asked, never judged by the model (the `after_image` rule of tool-result images; test `an_image_the_person_attached_taints_the_actions_that_follow`) |
| `rewind.list` | none | `{checkpoints:[{name,when,after_message,files}]}` of THIS session only |
| `rewind.dry_run` | `{checkpoint?}` | `{token,entries:[{shown,kind,size,reason}]}` |
| `rewind.apply` | `{token}` | `{restored,removed,skipped,failed,changed}`; a protected path (the union of what the tools ask about and what they refuse outright, folded and alias-reduced on every OS: `.git` and hooks, shell, CI and package-manager configuration, `.env*`, see permissions.md, `synthesis_permissions::is_protected_path`) is never restored or removed, in the plan and again when applied, and its skip reason lists the set and says to revert by hand; the token is single use, valid 10 minutes, for this session and exactly the dry run it was issued for (the apply plans again and compares); any attempt with another token spends it; refused while a task runs, a dialog waits or a compaction runs |
| `clean.plan` | none | `{plans:[{scope,token,counts}]}` for the three scopes; the own session is never in a plan |
| `clean.apply` | `{token,backup}` | the result counts (also limited to one per 250 ms; the window's confirmation for the `All` scope lists the counts and says it deletes the sessions stored inside WSL, and needs the typed word); same token rules as the rewind (a plan of another scope, an old plan or a wrong token deletes nothing); the store checks every session again |
| `memory.list`, `memory.retrieve {query}`, `memory.show {id}` | | `{records,note}` / `{text}`; project scope only in a trusted folder with memory on, else the user scope |
| `memory.add {text,user}`, `memory.forget {id}` | | `{text}`; trust `owner` (the person typed and confirmed it in the window), secret-shaped text, over 2000 characters or 40 lines refused |
| `memory.note {text,user}` | | `{text}`: a `#` note appended to an instruction file by the engine's own `Notes::save` (contained in the project, never through a link); a project note (`user:false`) is refused unless the engine trusts the folder. The engine cannot tell whether the person confirmed a note: it trusts its client (the window) for that, as for every protocol call |
| `config.effort` | `{effort}` | a tier the model declares, or null (auto); saved in the engine's state and applied |
| `context.set` | `{value}` | `1m`, `200k`, `128000` or `unset`: writes `limit.context` of the model in use into the engine's own user `synt.json` (a provider declared there, no link); applies from the next start |
| `doctor.summary` | none | `{rows:[{level,text}]}`, 20 s limit |
| `mcp.list`, `mcp.add`, `mcp.remove` | `{name,url,transport}` / `{name}` | `add` takes a REMOTE server only: an `https` URL (no `$`, no spaces, 2 KiB; `http` is refused), `http` or `sse` transport, into the engine's USER `synt.json`, with `synt mcp add`'s name checks and no more than 32 servers added this way, serialized with a lock file. The URL is parsed and judged by `synthesis_mcp::check_remote_url` at add time AND the connect path of every transport applies the same address blocklist: no user:password, no loopback host (not even `localhost`), no private, link-local (the cloud metadata address `169.254.169.254`), CGNAT or multicast address, and a name that does not resolve or resolves to one is refused; the streamable-HTTP transport follows a redirect only for 307/308 within the same origin (a redirect to another host, a private one included, stops with its own status). At connect every transport (streamable HTTP, SSE, WebSocket) resolves the name itself through a guard resolver (`synthesis-mcp/src/guard.rs`) that filters EVERY answer with `synthesis_platform::net::ip_blocked` and hands only the validated addresses to the connector, so the address that was checked is the address connected to (DNS rebinding cannot lead to a private host; an IP literal is checked directly). The connect-time check is strict for every host except an explicit loopback name or address in a hand-written config (`localhost`, `127.0.0.1`, `[::1]`: `http` allowed there, as before): `https` only, a failed lookup fails closed. A protocol-added server is never loopback (refused at add), so it is always strict. Redirects stop at another origin. A `command` (stdio), `env` (`LD_PRELOAD`, `PATH`, ...) or `header` (`${VAR}` would send an engine secret to a client-chosen URL) is refused, and so is replacing a server (no `force`): running code or carrying secrets is never done by a protocol call; if a stdio server is ever needed here it goes through the engine's approval dialogs, never automatically. A server name never contains `__` (see permissions.md). `remove` opens the user file only (a project-scope entry is not in it) and refuses a name a project server shadows in the live session |

Images are held in the engine's memory until the `send` that names them (the local window does the same: the bytes travel inside the session's event); they are dropped when the session restarts. Known limits: `/memory edit` and `/memory review` are not available in WSL mode; the rewind result does not tell the Diff tab which files came back (the events refresh it); `fs.git_status` and `fs.git_diff` exist in the engine and `Remote` but the window does not call them yet (the Diff tab is built from events and the tree marks changed files from `fs.list`); `mcp.add` and `mcp.remove` have no window command yet; the local `read_preview` of the window does not refuse hard links (the engine's does).

**Trust (PR3a).** The engine decides; this is the same code as the local engine (`crates/synthesis-app/src/trust.rs`: `launch_common`, `remembered_trust`, `TrustCheck`, the refusal rules and the MAC-signed store of `synthesis_session::trust`). The start report carries the same snapshot as `trust` (the dialog needs no call; `/trust` refreshes it in the background). `trust.set` refuses every mode when the configuration cannot be fingerprinted (a session grant without a manifest would run unchecked). `trust.state` reports the root the grant would cover, the refusal (filesystem or drive root, home or a parent of it, the config folder), whether the configuration can be fingerprinted (`unfit`), the remembered state (`no` | `trusted` | `changed` with the changed file names), the parent that may be offered, whether the sandbox enforces and the listed rows. `trust.set`: `session` grants this process only (kept for the root and the manifest, checked again before anything of the project runs, carried across this process's restarts, gone with it); `remember` and `parent` write the MAC-signed row (and for `parent` the project's baseline) with the engine's key, and the session restarts trusted-inert (data only: no hooks, MCP, allow rules, env, providers); `deny` is "Not now". The manifest is computed at the answer and compared again after the configuration is loaded and before any hook or MCP server runs (`pre_start`); a change ends the start (and the restart falls back untrusted). A remembered trust is also honoured at every later start, by the engine, when the rows verify, the configuration is unchanged and the sandbox enforces. The client cannot mark anything trusted without `trust.set`, cannot name a root to trust or revoke (only one the engine listed), and `set_mode` still refuses bypassPermissions, while a restart returns to the default mode. `start` still refuses `--trust-project` and `--approve-mcp`.

**Trust boundary (PR1 hardening).**
- The engine starts untrusted for project configuration: `synt engine --stdio` refuses `--trust-project` and `--approve-mcp`; trust comes only from `trust.set` or a verified remembered row (see Trust above).
- A remote `Engine` takes `cwd` and `root` from the folder the person chose on the host, never from the engine; what the engine reports is kept as display text (`remote_cwd`, `remote_root`). `/memory`, `#` notes, `/doctor`, `/effort`, `/context` and `/mcp` are calls to the engine (protocol 3); the Trust dialog is built from `trust.state`. `Engine::mode()` is the mode the engine reported (in `start`, and after each accepted `set_mode`); bypassPermissions is never entered or offered remotely, and a plan reply may continue only in default or acceptEdits.
- The protocol channel is private (unix): the engine dups fd 0 and fd 1 to close-on-exec handles, then points fd 0 at /dev/null and fd 1 at stderr, so hooks, `$EDITOR` and other descendants cannot read requests or forge lines. Windows has no equivalent without unsafe code (not used there today; the engine runs inside WSL).
- Client limits: at most 5000 lines and 32 MiB per second, 64 open asks, 100 unreadable lines or repeated hellos, a 256-request writer queue; past a limit the engine is killed. A watchdog kills an engine that owes a line (a task runs, a call waits) and is silent for 10 minutes. `close` waits up to 30 s (SessionEnd hooks, MCP), then stdin EOF with a 3 s grace, then kill. Known limit: the window's own queue has no readable length, so the rate limits bound its growth, not its size.
- The child gets only an allowlisted environment (`remote::allowed_env`: paths, locale, proxy, TLS roots, temp, `XDG_*`, `LC_*`, `SYNT_*`, `SystemRoot`); stderr is piped, capped (200 lines of 2 KiB), made printable and logged, never forwarded raw.
- Decided (owner, ADR-015): the provider API key lives where the engine runs and is never copied; trust is the engine's (above). A key is never passed in argv.

## 8.1 Sandbox on WSL (PR4)

The engine inside WSL2 runs commands only under bubblewrap plus a seccomp filter (Windows interop, Windows drives, WSLg and AF_VSOCK are closed or hidden), best-effort is enforce there, and a project on a Windows drive (`/mnt/c/...`) is ALWAYS refused because `.git/hooks` and `.synt` cannot be protected on drvfs: keep projects in the Linux filesystem. Consequences for the launcher and the ADR on WSL: the desktop must tell the person that bubblewrap is required (`sudo apt install bubblewrap`), that `--sandbox off` is the only unconfined mode there, and that interop stays open for user-owned MCP servers, the browser worker and `!` commands. Details, limits and tests: `docs/specs/sandbox.md`. When the WSL launcher section and its ADR merge, they must cite this text.

## 9. Agent inside WSL2 (Windows, ADR-015)

Setting (the user AND the managed settings files, managed wins; never a project, local or `--settings` file; Settings > Execution > WSL): `synt.desktop.wsl.enabled` (bool, default false) and `synt.desktop.wsl.distro` (text; empty is WSL's default distro). The engine is started as `synt engine --stdio --host desktop --max-cost-usd N`: `N` is `synt.desktop.max_cost_usd` (number > 0, default 10, per task) and `synt.desktop.no_cost_cap: true` is the explicit way to run without one (docs/UNATTENDED.md); `--host desktop` keeps the interactive behaviour (edits land in the opened folder, no worktree, no default wall cap). The toggle exists on every OS and is shown disabled with "Windows only" on macOS and Linux; on Windows it is disabled with the reason when `wsl.exe --status` fails. Code: `apps/desktop/src/wsl.rs` (pure logic over an injected `wsl.exe` runner), started from `tui_view/driver.rs` through `Engine::start_remote` (the same seam a later in-WSL Super Agent link can use).

- **Command.** `C:\Windows\System32\wsl.exe -d <distro> --cd <linux cwd> --exec <synt> engine --stdio` (the path comes from `SystemRoot`, never from `PATH`). wsl.exe gets the allowlisted environment without any `SYNT_*`, and nothing is exported into the distro (no `WSLENV`). Hello may take 60 s (cold distro, "starting distro"); every other call is bounded.
- **Distro.** `wsl.exe -l -v` (UTF-16LE, BOM or none, CRLF; `*` marks the default; Running/Stopped; VERSION). WSL1 is refused with the `--set-version` hint. Stopped is not an error: wsl.exe boots it.
- **Engine binary.** `$HOME/.synt/bin/synt`, else `/usr/local/bin/synt`, found by `/bin/sh -c` (no login shell, fixed `PATH=/usr/local/bin:/usr/bin:/bin`, so neither a profile nor the Windows `PATH` WSL appends can supply it); a path under `/mnt/` is refused. Folders use `/usr/bin/wslpath`. `synt --version` must show exactly this app's version. If it is missing or differs the window shows the install command text (the versioned release's `install.sh` (`releases/download/v<version>/`) with `SYNT_VERSION` and `SYNT_INSTALL_DIR=$HOME/.synt/bin`) and runs nothing. No auto-install; an Install button is PR4.
- **Folders.** The agent works on Linux paths. `\\wsl.localhost\<D>\x` and `\\wsl$\<D>\x` become `/x` only when `<D>` is the selected distro (another distro is refused); `C:\x` goes through `wslpath -u` run in the distro, never a guess. The host-side session folder stays the Windows path the person chose (file tree, Reveal: `wsl::to_display`).
- **Errors shown.** wsl.exe missing or `--status` failing (toggle disabled), no default distro, WSL1, distro did not start in 60 s, binary missing, version mismatch, engine crashed (the last 5 sanitized stderr lines are appended; wsl.exe's UTF-16 messages are readable).
- **Settings and policy.** Schema scope `UserManaged`: the keys are read from the user file and the managed file only (never project, local or `--settings`), managed wins per key, like the core loader's last layer. `wsl::read_setting` reads both with the core's `read_json` (BOM tolerated). A managed `enabled=true` forces WSL mode and the user cannot switch it off; a managed `enabled=false` cannot be overridden by the user file; a managed `distro` wins. The Settings view shows the origin and locks a managed key ("set by the managed settings file"). Absent: off. Present but unreadable, over 1 MiB, not JSON, or a wrong type: the start is refused with the reason, never the local engine. Project and local files are never read. Folder components `.`, `..`, or ending in `.` or a space are refused; error text with names from wsl.exe or the distro is made printable.
- **Fail closed.** While WSL mode is on (or forced by policy) no launch may start the Windows engine: `driver::build` returns through `wsl::start` before the only local `Engine::start_with`; `wsl_plan` classifies every `Target` (an exhaustive match; a new `Target` must decide): a first start and `/new` are new engine processes, a model change, trust, close and close-workspace are calls the running engine answers by restarting its session, a resume is in place for a session of the engine's folder and else a new process in that session's folder (the folder comes from the engine's own list, turned into the distro's UNC path and checked like any chosen folder). `wsl_build` returns before anything local: the host's `synt.db` is never opened for a WSL workspace (lists, previews, close, usage come from the engine; `/context`, `/effort`, `/doctor`, `/mcp`, `/memory`, rewind, clean, the file tree and the preview are engine calls), and after a restart the reported folder is checked again with `check_reported`. `Engine::start` and `start_with` are `pub(crate)` (integration tests use `engine::for_tests`, feature `local-engine-for-tests`, a dev-dependency only), and a test checks all targets and that no source but `driver.rs`, `shot.rs` and `engine.rs` names them (whitespace and aliases included). The settings key shape must be the full path `synt.desktop.wsl.*`: a top-level, `synt.` or `synt.desktop.` `enabled`/`distro` is ignored, and a wrong type on the path refuses the start. The Settings view asks `wsl.exe --status` again each time it opens, on a worker thread with a 4 s limit (the toggle shows "Checking WSL..." and stays locked meanwhile). `scripts/check-release-features.mjs` (CI desktop job and the release build) fails if `local-engine-for-tests` could reach a release build. Reveal paths: no `.`/`..` component, none ending in `.` or a space (also the distro), no `%`; a trailing `\` is dropped before Explorer's quoted argument. A settings file that cannot be read or validated refuses the start. The engine's reported folder must equal the Linux path asked for and its root be that folder or an ancestor (`wsl::check_reported`), else the start is refused (open the real path, no links).
- **UI.** While the distro boots the working line says "starting distro". `/reveal [path]` shows the session folder, or a Linux path the agent printed, in the system file manager (`/mnt/<d>/x` becomes `D:\x`, other paths `\\wsl.localhost\<distro>\...`); only absolute local paths are accepted (a drive path, or a share of a WSL distro; never a URL, another UNC share or a relative path), paths with quotes, `| < > * ?` or control characters are refused, and Explorer gets the documented `/select,"path"` as one raw argument; code in `reveal.rs` and `wsl::reveal_path`.
- **WSL mode is NOT isolation.** (PR4, section 8.1 and `docs/specs/sandbox.md`, closes interop and the drives inside the sandbox; the text below is the state before it.) Until the sandbox work of PR4, the agent in the distro can run Windows programs (interop) and write the Windows drives (`/mnt/c`); the Linux sandbox does not stop that. Treat it as the same trust as the local engine.
- **Keys and settings.** They live inside WSL (`~/.synt`). Settings edits the Windows file; its notice says engine settings and keys are WSL-side. Prefer `{file:}` provider keys: `wsl.exe --exec` does not load the shell profile, so `export` lines in `.bashrc` do not apply.
- **Not blocking, not silent.** Store calls the window makes after start (`/trust`, `/trust revoke`, `/rename`, `/compact`, `/clear`) run on worker threads and answer as messages (a visible "working" note, a 15 s bound); `--resume`, `--continue`, `--fork-session`, `--trust-project` and `--approve-mcp` are refused in WSL mode (never ignored); Settings does not read or revoke the Windows trust store in WSL mode; workspace keys of the engine are compared as issued (never canonicalized or case-folded on the host); `#` notes, `/memory` and `/mcp` never touch the host.
- **Store and trust (PR3a).** Workspaces, sessions, previews, usage, resume, new, close, close-workspace, rename, model, compact, clear and trust go over the protocol (section 8); trust is decided by the engine and stored WSL-side. A session-only trust ends with its engine process (a session in another folder, or `/new` elsewhere, asks again). **Files and settings (PR3b).** The file explorer and its preview, pasted and dropped images, `/rewind`, `/clean`, `/memory` and `#` notes, `/effort`, `/context`, `/doctor` and `/mcp` are protocol 3 calls run on background threads (a visible working note, bounded timeouts: 15 s, 30 s for scans, doctor and plans, 5 minutes for a rewind or a deletion, which the engine finishes); a failure is a note, never a fallback to the Windows engine, the host's store or the host's file system. Interop (running Windows programs from the distro) is to be blocked by the sandbox in PR4.
- **Tests.** Parsing, path table, probe, launcher and settings are unit tests in `wsl.rs`; `apps/desktop/tests/remote_engine.rs` runs the whole path against a fake `wsl.exe` (the test binary) on every OS. Real WSL2 on Windows is UNVERIFIED.



## Command pickers and session-scoped tabs (2026-11)

- A slash command with options opens a picker when typed WITHOUT an argument (`apps/desktop/src/menu.rs`, `PickerKind::Menu`): `/effort`, `/verbose`, `/focus`, `/images` (when attached), `/agents`, `/context`, `/permissions` (list, allow, remove), `/trust` (list, ask, revoke), `/memory`, `/panels` (every panel with its on/off state; a pick flips it and the picker stays open). `/model`, `/resume`, `/send`, `/rewind`, `/clean`, `/close-workspace` already had pickers. The current value is marked `*` and holds the highlight; arrows, click, Enter, Esc and type-to-filter work as in the model picker (digits are filter text). Free-text arguments (allow RULE, memory add, another context size) close the picker and put the command in the input box. Typed arguments still work. Not pickers: `/rename`, `/name`, `/open`, `/reveal`, `/compact` (free text), `/diff` (its tab lists the files), and commands with no options.
- The tabs follow the open session: the file explorer tree is keyed by an epoch that is bumped on a session switch, so a scan or file read begun for the previous session is dropped; the selection and expanded folders are kept per session id; `attach` now replaces the diff, command and browser panes with those of the session being opened. While a session that is not open is previewed from the store, the Diff, Terminal, Browser and Files tabs say "Open this session (Enter) to ..." (the previewed session's folder and data are not known without starting it).

## Mode switch: TUI <-> Super Agent (sessions; owner decision 2026-11-25, "option H")

Switching mode is a UI swap: every plain session carries over live, a running turn keeps running with no waiting and no interruption, and no engine or session lock is ever closed by a switch. Only plain sessions move; goals, outcomes, workers and the sessions the conductor started stay in the Super Agent view (so the TUI button is offered from every frame).

Where sessions live: the Super Agent keeps one embedded `TuiView` per session tab in `SessionHost` (no cap on sessions); the TUI view keeps one session. A session is the `LiveUi` of a view (`tui_view/driver.rs`), and it moves between views whole (`TuiView::take_live` / `put_live`, `driver/swap.rs`): the engine, the lock, the pending asks, the event pump and the session's detached tasks follow it (they report to the session's `Owner` handle, which `put_live` re-points); only what belongs to a view (the prompt subscription, key and quit hooks, the clock) is dropped on take and made again on put. The module comment of `driver/swap.rs` lists every task and who owns it. A `LiveUi` is never dropped by a move: `put_live` returns the session it displaces, `hand_over_session`, `SessionHost::take` and `adopt` hand it over, and the only close is the deliberate `close_live` of a hand-over that has no host.

On TUI -> Super Agent (`Shell::go`, also via Settings): the TUI's session (when it has an engine or one is starting) becomes a tab (`SuperAgentView::adopt_plain`) and the TUI view keeps an empty session (no engine; it starts a new one on the first line, like a first start). On Super Agent -> TUI: the plain session most recently given a task by the person (or by the orchestrator) or that answered comes into the TUI view (`take_plain` removes its tab; the session the TUI held, if it has one that is not newer, becomes a tab). That is the focus rule in both directions: each session carries a strictly increasing `activity` stamp set when the person sends a line, when the orchestrator sends one, and when a turn ends; the highest stamp is in front; with no activity anywhere the session the person came from is. Ties cannot happen (a global counter).

TUI sidebar: the sessions hosted hidden are rows of the Running panel of their folder's workspace (`Live::hosted`, pushed by the shell from the host; a row exists before the session has a stored message), in the existing session-row style with the live state from the hosted view itself (running spinner, "waiting approval" mark, idle), not the store's column. A click (or Enter, or `/resume`) on such a row does not relaunch anything: the shell brings that session into the TUI view (`WantHosted`) and the session the TUI held becomes a tab. An ask from a hidden session counts for the Super Agent button and is a "Needs you" row (`Shell::refresh_hosted`; the badge counts a session's row once); `open_waiting_session` brings a hidden session into the TUI when the TUI is open, else opens its tab.

Not moved with a session (state of the view and its panes): the Terminal and Browser panes and the Files/Diff reads stay with the view; the shells of a session that leaves the Super Agent end with its old tab view. Single writer: the session lock is never bypassed; a session is hosted in exactly one place. A replaced TUI session is not stopped (a task in the TUI still refuses a relaunch while it runs, as before); a `/resume` that replaces an embedded frame still opens the resumed session in a tab of its own.

Scope: a session id means something only in one store, the host's (`local`) or the engine's in a WSL distro (section 9); moving a live session never resolves an id, so scope does not matter for the swap. Super Agent sessions in WSL: the embedded view starts its engine through the same `driver::build`, which goes through `wsl::start` whenever WSL mode is on, so with the toggle on every Super Agent session is a WSL engine (scope `wsl:<distro>`). UNVERIFIED on a real WSL.

