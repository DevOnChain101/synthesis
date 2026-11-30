# Spec: Configuration, layering, env vars, credentials — reviewed 0.1

Tags as in events.md. "Faithful port" means golden-tested equality with Node (eval-and-golden.md §B.2).

> Naming (owner decision 2026-10-30): the product, its directories, files, settings key and variables were renamed from Nemo to Synthesis (`~/.nemo` to `~/.synt`, `.nemo/` to `.synt/`, `nemo.json` to `synt.json`, `NEMO.md` to `AGENTS.md`, `NEMO_*` to `SYNT_*`, settings section `"nemo"` to `"synt"`). The `[from-node ...]` tags cite the Node reference, which still uses the old names. Synthesis never reads the old names; `synt doctor` detects them and prints the migration steps.

## 1. Directories [from-node]
- `SYNT_HOME` = `$SYNT_HOME` or `~/.synt` [auth.js:26-28, config.js:250]. Holds everything Synthesis owns. The real user home (`~`) is a separate value, used for `~` expansion and for Claude/Codex discovery; the two must never be conflated [agent.js:298-302].
- Project root = nearest ancestor of cwd that contains `.synt/` or `.git/`, else cwd [claudecfg.js:411-419].

## 2. Files

| File | Scope | Format | Notes |
|---|---|---|---|
| `$SYNT_HOME/synt.json` | user config | JSON, `$schema:"config.json/v1"` required | providers, model, aliases, profiles, MCP [config.js:229-231, configschema.js:13] |
| `<cwd>/.synt/config.json` | project config | same schema | read from **cwd**, not the project root [config.js:278] |
| `$SYNT_HOME/state.json` | last-used values | `{model?, effort?, autocompact?}` | written by /model, /effort, /autocompact [state.js:3-46] |
| `$SYNT_HOME/auth.json` | credentials | `{"<provider>":{"type":"api","key":str}\|{"type":"token","token":str}}`, mode 0600 | plaintext [auth.js:57-78] |
| `$SYNT_HOME/settings.json` | user settings | JSON; unknown keys ignored, but a file that exists and is malformed / not an object / unreadable is a hard error: `synt run` exits 2, so its deny rules are never silently dropped (owner decision D5) | `permissions{allow,deny,ask,additionalDirectories,defaultMode,blockReadsOutsideWorkingDirectories}`, `hooks`, `disableAllHooks`, `autoMode{environment,allow,soft_deny,hard_deny,classifyAllShell,useAutoModeDuringPlan,model}`, MCP approval lists [claudecfg.js:145-183, 250-258] |
| `<projectRoot>/.synt/settings.json` | project settings | tolerant JSON | `defaultMode` `auto`/`bypassPermissions` ignored here [claudecfg.js:143,166]; `autoMode` and `blockReadsOutsideWorkingDirectories` are user-only [claudecfg.js:250, 260-262]; `autoMode.model` [new] = model name (same provider as the session) for the auto-mode judge, default the session model; `bypassPermissions` is never taken from settings, only from the `synt run --permission-mode` flag or the CLI confirmation dialog |
| `<projectRoot>/.synt/settings.local.json` | local settings [new] | like project (same trust rules: untrusted = deny/ask/safe modes only); meant to be gitignored, `synt` writes `.synt/.gitignore` with it | where "allow always" persists `permissions.allow` rules (trusted projects only; a file that cannot be parsed is never overwritten) |
| managed file [new]: macOS `/Library/Application Support/Synthesis/managed-settings.json`, Linux `/etc/synthesis/managed-settings.json`, Windows `C:\ProgramData\Synthesis\managed-settings.json` | organisation settings | same strictness as user (malformed = hard error); no environment override | same keys as the user file. Precedence **managed > CLI flags > local > project > user**. `deny`/`ask` (and all other lists) are unions, so no lower layer, CLI flag or allow rule can remove a managed deny; a managed `permissions.defaultMode` (not bypass/auto) overrides `--permission-mode` for the initial mode (the person can still cycle modes in the CLI) |
| `~/.claude/settings.json`, `~/.claude.json`, `<projectRoot>/.mcp.json` | Claude Code sources | tolerant JSON | read only when `synt.json` has `claude.readUserConfig: true` [claudecfg.js:780-789, 803] |
| `AGENTS.md` / `CLAUDE.md` / `.claude/CLAUDE.md` in each directory from the workspace root down to cwd (not `~`), plus the private `CLAUDE.local.md` | memory | Markdown with `@imports` | per directory only the FIRST non-empty of AGENTS.md > CLAUDE.md > .claude/CLAUDE.md is loaded (owner decision D2); root to cwd order; 32 KiB combined cap (also per file); imports as before [claudecfg.js:374-399] |
| `$SYNT_HOME/{agents,skills,commands}/`, `<projectRoot>/.synt/{agents,skills,commands}/` | extensions | frontmatter Markdown | built-in skills ship with the binary [claudecfg.js:823-837] |
| `$SYNT_HOME/projects/<sanitized-cwd>/memory/*.md` | auto-memory (staged by `synt import claude`), loaded at the lowest priority: `MEMORY.md` first, 8 KiB per file, 16 KiB total, untrusted data; the key is the workspace root or the launch dir | Markdown | [claudecfg.js:813-821] |

## 3. Layering (lowest → highest) [from-node config.js:3-24, 247-310]
1. Built-in defaults: providers `anthropic` + `openai` (official base URLs), `maxTokens: 32000`, aliases `opus|sonnet|haiku|fable` with null targets, no default model [config.js:45-81].
2. `$SYNT_HOME/synt.json` (deep merge; `providers.<id>` and `aliases` merged per key [config.js:87-106]).
3. `state.json` `model` (the last /model choice; marks the model non-explicit, so it may fall back to the same family [config.js:265-276]).
4. `<cwd>/.synt/config.json`.
5. Environment variables (§4).
Settings files (permissions/hooks) are concatenated in the order user Claude (if enabled) → user Synthesis → project; allow/deny/ask lists are unions, scalar values: last one wins [claudecfg.js:157-183]. Provider entries also accept the OpenCode `provider` key, `npm`, `options.*`, and `{env:VAR}` / `{file:path}` substitution [config.js:26-29, 147-162].

## 4. Environment variables [from-node]
Only `SYNT_*` is read for Synthesis's own settings and keys (ADR-011); the Node reference's `NEMO_*` names map one to one (`NEMO_X` is now `SYNT_X`) but are NOT read.
| Var | Effect |
|---|---|
| `SYNT_HOME` | data directory |
| `SYNT_PROVIDER` | provider id targeted by the flat vars below (default `anthropic`, case-insensitive) [auth.js:89-100] |
| `SYNT_API_KEY` / `SYNT_AUTH_TOKEN` | credential for `SYNT_PROVIDER` only; the token wins over the key [auth.js:94-100] |
| (gate) | when `SYNT_PROVIDER` is unset the target is the default `anthropic`, and these two are sent only while its URL is `https://api.anthropic.com`, `SYNT_BASE_URL`, or unset; otherwise `synt run` and `synt doctor` say "SYNT_API_KEY is only sent to the vendor URL; set SYNT_PROVIDER=<id> or SYNT_BASE_URL, or use a {env:NAME} apiKey". A `{file:}` credential is also refused for another tool's secret stores (~/.ssh, ~/.aws, ...), system and network paths, the state files of the synt home, and anything that is not a regular file of at most 4 KB. |
| `SYNT_BASE_URL` | base URL for `SYNT_PROVIDER`; creates that provider entry if missing [config.js:180-196] |
| `SYNT_CUSTOM_HEADERS` | `Name: value` lines, merged into the provider's headers [config.js:137-145] |
| `SYNT_MODEL` / `SYNT_SMALL_MODEL` | model overrides (explicit, never swapped) [config.js:293-299] |
| `SYNT_DEFAULT_<ALIAS>_MODEL` | alias target [config.js:198-209] |
| ~~`CLAUDE_CONFIG_DIR`, `CODEX_HOME`~~ | Node reads these for import/`readUserConfig` [claudecfg.js:795, importcodex.js:234]. **Rust does not read them** (rule: only `SYNT_*` env vars are read); import takes an explicit path flag or the default `~/.claude` / `~/.codex` locations (`synt import claude`, see docs/IMPORT.md) |
`ANTHROPIC_*` and `OPENAI_*` are never read [config.js:11, auth.js:4]. Children (Bash, hooks, `!`) get the env minus `^SYNT_(?:[A-Z0-9]+_)*(?:API_KEY|AUTH_TOKEN|TOKEN)$` [auth.js:42-55]; hooks also get `SYNT_PROJECT_DIR` and `CLAUDE_PROJECT_DIR` = cwd [hooks.js:122].

## 5. Credential resolution [from-node auth.js:121-134]
env (gated to `SYNT_PROVIDER`) > provider config `authToken`/`apiKey` (after `{env:}`/`{file:}` substitution, or the saved key a `{secret:NAME}` refers to, §8 amendment 1) > credential store. A `token` credential is sent as `Authorization: Bearer`; an `api` key as `x-api-key` (Anthropic) or Bearer (OpenAI) [providers/anthropic.js:45-53, providers/openai.js:87-89]; `authHeader` can override [configschema.js:160].

## 6. Schema versioning [from-node configschema.js:1-56, docs/config.schema.v1.json]
- `synt.json` and `.synt/config.json` MUST declare `$schema: "config.json/v1"`; a missing or unknown `$schema` is a hard error; unknown keys are errors (closed schema); file limit 1 MiB; at most 12 diagnostics; diagnostics never echo file contents [config.js:118-121, configschema.js:16-31].
- Rust ports this validator faithfully (golden cases include every error message).
- Rule for the parallel run [new]: Rust adds NO keys to `config.json/v1`; Node would reject them. Rust-only settings (budgets, verification, sandbox, compat switches) live under a top-level `"synt"` object in `settings.json`, which Node's tolerant reader ignores [claudecfg.js:158-183]. `config.json/v2` is allowed only after cutover.

```json
// $SYNT_HOME/settings.json (Rust-only section, draft)
{"permissions":{"allow":["Bash(npm test:*)"]},
 "synt":{"budget":{"max_turns":50,"max_tool_calls":200,"max_verify_attempts":3},
         "compat":{"write_node_transcripts":true}}}
```

### 6.1 Rust-only `synt` keys read by `synthesis-cli` [new]
```json
{"env": {"RUST_LOG": "info"},
 "synt": {
   "verification": {"inferred_only": "cap_unverified", "max_attempts": 3,
                    "checks": ["make lint", {"id": "unit", "text": "unit tests", "command": "make test"}]},
   "pricing": {"anthropic/claude-sonnet-4": {"input_per_mtok": 3.0, "output_per_mtok": 15.0}}}}
```
- `synt.verification` (user file, or project file when trusted; keys shallow-merged): `inferred_only` = `cap_unverified` (default) | `allow_passed` (verification.md §3 rule 4); `max_attempts` = integer 1..100 (overrides `synt.budget.max_verify_attempts` for the gate and the session budget); `checks` = extra REQUIRED checks, each a command string or `{id?, text?, command}`, run in the sandbox as user-declared criteria (so they gate completion exactly like `--criteria-file`; they do not disable or replace inferred checks, and have no per-check timeout: synthesis-verification has no field for either yet). Unknown keys and invalid values are ignored with a diagnostic that names the key only. Headless `synt run` applies `checks`; the interactive app does not yet.
- `synt.context` (USER file only): `auto_compact` = `false` disables proactive compaction (default `true`; the reactive compaction after a provider context-overflow stays, up to 3 per task; HTTP 413 and request-size errors count as overflow; the verbatim tail keeps the newest message and drops images over 4 MiB, and requests carry images only for the 2 newest image messages, 8 MiB); `auto_compact_threshold` = number 0.5..0.95 (default 0.85, out-of-range values are clamped with a diagnostic naming the key): before each model request the harness estimates the context size (the previous response's provider-reported input tokens plus a chars/4 estimate, images by size (1 token per 600 bytes, 1500..8000 each), calibrated against provider usage, for what was added since) and compacts when it reaches threshold x the model's context window (200000 if unknown, see §6.2). It then continues the same turn. A compaction that frees less than 15% pauses auto-compact for 5 requests with a `notice` warning; a summarizer failure emits `context.compaction_failed` and retries after a growing pause. The PreCompact hook runs first; its `additionalContext` is added to the summary instructions. PreCompact fails open like every event except PreToolUse/UserPromptSubmit, so a hook cannot cancel a compaction. `synt doctor` prints the effective values.
- `synt.mcp.toolSearch` (USER file only): `"auto"` (default) defers MCP tool schemas behind the `ToolSearch` tool once they take 10% of the context window, `"on"` always defers, `"off"` sends every schema (tools.md §6, Tool search). A project file cannot change it. Any other value keeps `auto` with a diagnostic naming the key.
- `synt.images.retentionDays` (USER file only): days a stored image (a pasted screenshot, or a screenshot a tool returned) is kept in the session store; default `30`, `0` keeps them forever, at most `3650`. "Removed" means rewritten in `synt.db`; this is exactly what is guaranteed: at the start of the interactive app, in every session untouched for that long, each image block of a message, each image inside a `tool_result`'s content, and each image anywhere in a message's `meta` becomes the text `[image removed after N days]` (message ids and order unchanged; `tool_use` inputs untouched). Freed pages are zeroed (`secure_delete`) and the write-ahead log is truncated with `wal_checkpoint(TRUNCATE)`, retried for half a second; if another process keeps the log open the app says so, and old copies stay in the log until the next checkpoint. A database locked by another process is skipped until the next start. No `VACUUM` (exclusive lock and a full copy). Not image-bearing, so not touched: `events` and their `payload_ref` files (events carry text only; tool events hold the text of a result, never its image), `tool_calls` (its refs are unused by the app). NOT rewritten: the Node-format transcript mirror (`synt.compat.write_node_transcripts`), backups and copies of the database, and the PNG files the browser tool writes under the session's artifact directory. Any other value keeps `30` with a diagnostic naming the key.
- `synt.cli` (USER file only; project, local and managed files are ignored with a diagnostic): the interactive app. `panels` = `{session, mcp, tools, activity, status, tokens, topology, usage}` booleans (default all `true`), `logo` = `"art"` | `"off"`, and booleans `show_thinking`, `queue_indicators`, `motion`, `mouse_capture`, `copy_on_select` (default `true`) `diffs_expanded` and `verbose` (default `false`; `verbose` also draws the internal chat rows, see docs/CLI-APP.md). A wrong type or an unknown key keeps the default with a diagnostic naming the key. Written by `/config` (atomic edit of this file; every other key is kept). Defined once in `synthesis-settings::UiSettings` (the desktop TUI tab keeps its own copy under `synt.tui`).
- `synt.secrets.deny` (user, managed and project settings; the lists are united, an untrusted project's list too, because it can only add): extra path patterns that count as secret everywhere the built-in secret-name rule applies, and, where a pattern names a concrete place, in the OS sandbox read-deny list. Detection is by path name, not content. Syntax and what is covered: docs/SECURITY.md ("Secret detection is by path NAME"). An invalid pattern is ignored with a diagnostic by pattern text (never a value); `synt doctor` lists the patterns the OS sandbox cannot enforce.
- `synt.orchestrator` (USER or MANAGED settings only; project, local and `--settings` files are ignored with a diagnostic, and managed wins key by key, so the organisation can force it off or on; shared by the CLI, the TUI and the Super Agent, never per surface; a copy under `synt.cli` or `synt.tui` is never read and `synt doctor` reports it): outcome orchestration, **off by default**. `enabled` (default `false`; it only records the choice, the store is migrated by the explicit enable step with a backup, see session-store.md C.6), `max_parallel_workers` 1..16 (default 2), `max_attempts_per_work_item` 1..10 (default 3 = first attempt plus 2 retries), `max_cost_usd` (legacy outcome ceiling, positive, no default, optional since slice D: a contract names no money, one that does is refused above this and attempts are capped by it; needs a price), `attempt.max_cost_usd` (legacy, same), `attempt.max_wall_secs`, `max_turns` 1..200 (default 50; provider calls per attempt, read-only attempts are capped at 80; owner decision 2026-11-25, replaces the money limit in later slices, see super-agent-s1.md section 5a), `max_tokens` 1..20000000 (default 2000000; raw total tokens per attempt from provider usage counts, no prices); both are refused when 0, negative, fractional or above the ceiling (never unlimited, never clamped), `worktree_retention_days` 1..3650 (default 7), `decision_expiry_hours` 1..720 (default 24), `idle_exit_minutes` 1..1440 (default 10). A wrong value is reported by key name only and the previous value kept, **except in the managed file: a value it states wrongly switches the feature off (`fail_closed`) instead of leaving the user's looser value in force.** Allowed hosts are not duplicated here: `synt.sandbox.network.allowedHosts` applies.
- `synt.approvals` (USER or MANAGED settings only; project, local and `--settings` files are ignored with a diagnostic; managed wins): Needs you mechanisms (docs/specs/approvals.md). `one_tap` bool (default `true`): a low-risk (T1) row may be answered with the recommended answer in one act. A wrong value is reported and the previous one kept, except in the managed file, where a wrong value or an unknown key switches one-tap off. `undo_seconds` whole number 0 to 30 (default 10, 0 = no hold and no Undo): how long an answer sent from Super Agent is held before it is applied; a wrong value keeps the previous one, and in the managed file a wrong value or an unknown key gives 10. The CLI never holds. These change attention, never authority: T2/T3 items always need their card. The batch and auto keys of the spec do not exist yet.
- `synt.browser.screenshots` (`withhold_when_secrets` default | `allow`; USER and managed settings only; project/local/`--settings` ignored with a diagnostic; managed wins key by key, so a readable managed file without the key leaves the user's value; an invalid user value keeps the default; a managed file that is unreadable, malformed, from a newer `synt.version`, or whose `synt`, `synt.browser` or `screenshots` cannot be read forces `withhold_when_secrets`): whether built-in browser screenshots (no other images) reach the model while a secret is registered or the page is credentialed (docs/SECURITY.md, docs/BROWSER-LOGIN.md).
- `synt.browser` (the other keys: USER settings file only; project, local, managed and `--settings` files are ignored with a diagnostic): `path` (absolute browser program; `SYNT_BROWSER_PATH` wins), `allow_with_mcp` (bool), `secrets` (name -> `{source: "{env:SYNT_..._PASSWORD}" | "{file:/abs/path}" | "{secret:browser/<name>}", origins: [exact origins], field_kind?: password|username|totp}`), `profiles` (name -> `{allow_domains: [...]}`), `login_timeout_sec` (10..3600, default 600), `allow_unsandboxed` (bool, default false), `approved` (`{profiles: [names], secrets: [{secret, origin}]}` pre-approvals for unattended runs). Semantics, threat model and limits: docs/BROWSER-LOGIN.md.
- `synt.shell` (USER file only): `user_commands_model_turn` = `false` stops the model turn that normally follows a `!cmd` (default `true`; `!!cmd` never has one); `user_commands_unsandboxed` = `true` runs `!cmd` outside the OS sandbox (default `false` = the same sandbox, policy and `--network` mode as the Bash tool, so the network is denied unless `--network loopback|allow`). Wrong types keep the default with a diagnostic naming the key.
- `synt.pricing` (USER file only, never the project's): key = `provider/model` (or bare model), values USD per million tokens: `input_per_mtok`, `output_per_mtok`, and optionally `cache_read_per_mtok` (default 10% of input) and `cache_write_per_mtok` (default 125% of input), and the long-context tier `long_above_tokens` / `long_input_mult` / `long_output_mult` (a request whose prompt is above the threshold costs the multiples; the built-in table has a 200k tier for models with a long context, see docs/UNATTENDED.md). Needed by `--max-cost-usd`: without a price for the model the run is rejected before it starts (exit 2). First-party models (`anthropic/claude-opus|sonnet|haiku*`, `openai/gpt-5*`, `gpt-4.1*`, `gpt-4o*`, `o3`, `o4-mini`) have an approximate built-in price (the dearer one of a family); a `synt.pricing` row always wins, and gateways or local providers have none. The config.json/v1 model schema is closed and has no cost field, so pricing lives here.
- `fallback` (top-level key of the USER `config.json`, ignored in a project file): `["provider/model", ...]`, at most 4. When the primary fails with a rate limit, overload or server error after its own retries and BEFORE the first byte, the same request goes to the next entry (event `model.failover`, switch sticky for the session). A stream that already started is never moved. The fallback's context window and output limit are not re-checked (the primary's are used).
- `env` (top level, Node's own-settings block): applied to command environments (Bash, hooks, verification) ON TOP of the `Env::child_env()` allowlist, never over a variable the allowlist already supplies (Node: "a variable from the environment wins"). Names are refused when secret-shaped (`synthesis-settings::is_secret_env_key`, listed by name in a warning) or malformed (`=`/NUL). Project-file `env` counts only with `--trust-project`. MCP stdio servers do not receive it (set `env` on the server entry instead).
- MCP: sources are synt.json `mcpServers`/`mcp`/`projects.<path>.mcpServers` (user), and project `.mcp.json` / `.synt/config.json` `mcp`/`mcpServers`. A project-scope server starts only with `--trust-project` plus approval via `--approve-mcp NAME` or the USER settings `enabledMcpjsonServers` / `enableAllProjectMcpServers`; `disabledMcpjsonServers` always wins. Tools are named `mcp__<server>__<tool>` for permission rules (`mcp__server` covers the server); results are labelled untrusted data. Servers are not OS-sandboxed.
- Custom agents: `<synthesis_home>/agents/*.md`, and `<project>/.synt/agents/*.md` only with `--trust-project`. Skills: `discover_skills`; names and descriptions go in the system context, project skills flagged untrusted.

### 6.2 Model info: context window, max output, vision [new]
Per field, the first of these that has a value wins:
1. `synt.json`: `limit.context` / `limit.output` and `capabilities` of the model.
2. The model-info cache, which is also what a fetch in this run fills (in place, so later tasks see it).
3. A tiny built-in table of documented limits, only for `api.openai.com` (its `/v1/models` reports no context length): `gpt-6*`, `gpt-4.1*`, `gpt-4o*` (`synthesis-providers/src/modelinfo.rs`, `OPENAI_KNOWN`; add a row only from a documented number).
4. Unknown. Compaction then assumes 200k, one warning notice per session says so (`context window unknown for <model>: assuming 200k; set limit.context`), `context.usage` carries `window_tokens: 0`, and the CLI shows `ctx 12.3k/?` instead of a percentage.

Fetching: at start, one background task per provider asks `GET /v1/models` (Anthropic: `max_input_tokens`, `max_tokens`, `capabilities.image_input`, `capabilities.effort.<tier>`; OpenAI-compatible gateways: `context_length`, `context_window`, `max_context_length`, `top_provider.context_length`, `max_output_tokens`, `top_provider.max_completion_tokens`). Contacted at start: the provider of this run, plus every other provider of the user's own config that has a credential and either declared `models` or `discover: true`; each is asked with its own key only. `discover: false` is never contacted, and a project's config adds no provider to this list. `synt.modelInfo.fetch: false` (user settings only; a project or managed file cannot set it) turns the startup fetch off entirely; the cache is still read, and `synt models --refresh` still asks explicitly. It never blocks the UI or the first prompt (the first task uses the cache or the fallback), is limited to 5 s, and any failure (offline, timeout, 401) is silent: a stale cache stays in use. `effort_tiers` are cached but `/effort` still follows `capabilities.effort_tiers` in `synt.json`.

Safety bounds on what a provider returns: a model id with a control, bidi, zero-width or other invisible character (or whitespace, or over 256 characters) is dropped, never stored or printed; a context window outside 1024..=100,000,000 is unknown; a max output below 16 is unknown and one above the window is clamped to it; a list page is read up to 8 MiB and 30 s (error beyond); `--refresh` allows 30 s per provider; a cache file over 4 MiB is ignored and the same checks apply when the cache is read. Everything printed goes through the display sanitiser.

Cache: `$SYNT_HOME/cache/models/<id>-<hash>.json` (`<id>` with unsafe characters replaced by `_`, a Windows device name prefixed `p-`, `<hash>` the first 8 hex digits of sha256 of the raw provider id), mode 0600, written atomically, no secrets: `{schema_version, base_url, protocol, fetched_at, models: {id: {context_window, max_output, vision, effort_tiers?, raw_capabilities?}}}`. Younger than 24 h = fresh (no network at start). A changed `baseURL` or protocol, an unknown `schema_version` or a corrupt file is ignored. `/model` restarts the session on the new `(provider, model)`, which reads its own entry. `synt models --refresh` ignores freshness and rewrites the cache.

### 6.3 `synt.desktop.sessions.warn_at` [new]
USER file only, read by the desktop app (not by `synthesis-settings`): integer >= 1, default 6 (anything else keeps the default). Starting a new session while that many or more are open shows a notice and still starts it; sessions are never limited (owner decision 2026-11-25). Listed in the Settings UI under Interface (`synthesis-settings-ui` schema).

## 7. Ported vs changed
| Area | Status |
|---|---|
| Layering, env vars, `$schema` validator, provider normalisation, model/alias family fallback (`resolveModelDefaults`, `bestModelForFamily` [config.js:312-416]) | faithful port, golden-tested |
| Settings merge, project-forbidden modes, user-only keys | faithful port |
| `readUserConfig` Claude-source gating | faithful port |
| Credentials in plaintext `auth.json` | changed [new], §8 |
| `effort` read straight from state.json, outside layering [config.js:31-32] | kept as is |
| Project config read from cwd while settings use project root | kept for parity; listed in Open |

## 8. Credential policy (ADR-011) [new]
1. API keys only. No subscription/OAuth login flow, no reuse of Claude Code/Codex tokens. `token` in §5 means a Bearer-style API key for a compatible gateway.
2. **The user manages their own keys.** Sources, in the §5 order: environment variables (`SYNT_*`, see §4) > provider config `apiKey`/`authToken` with `{env:NAME}` / `{file:path}` substitution. Recommended practice: keep keys in environment variables or a secrets file outside the repo.
3. **No OS keychain, no credential store written by Rust** (replaced by amendment 1 below for keys saved from the desktop Settings). `synt` (Rust) never creates or modifies `auth.json`, and has no `auth login` / `auth migrate`. During the parallel run it MAY read a legacy `$SYNT_HOME/auth.json` created by the Node CLI, read-only, as the lowest-priority source.
4. `synt auth status` (Rust) reports, per provider, which source supplied the key and a masked value (`abcd…wxyz`) [auth.js:80-84]; it never prints full keys.
5. Secrets never enter events, logs, transcripts or artifacts (events.md §5). Child processes (Bash, hooks, `!`) get the env minus the key-pattern in §4 [auth.js:42-55].

> **Amendment 1 (owner decision 2026-11-29): API keys saved from Settings.** ADR-011 stays in force: API keys only, no
> subscription or OAuth login, no reuse of another tool's tokens, only `SYNT_*` environment variables. Point 3 ("No OS keychain, no
> credential store written by Rust") is replaced by: Synthesis keeps a key store for API keys that the person enters in the
> desktop Settings. (1) The store is the operating system's credential store (macOS Keychain, Windows Credential Manager, Linux
> Secret Service); where none is usable, and only after the person agrees in a dialog that says so, an owner-only file in the
> synt home. (2) Only the `secret.set` / `secret.delete` methods of the engine's stdio owner channel write it, and only the desktop
> Settings calls them, from an explicit action of the person; the model, tools, hooks, MCP servers, peers, the orchestrator,
> project files and managed files never write it. (3) A provider config refers to a stored key as `{secret:NAME}`; the reference is
> never resolved from a project layer. (4) Each stored key is bound to its provider id, base URL and protocol; a change of any of
> them makes the key unusable until it is entered again. (5) Stored values are registered with the session redactor, are hidden
> from sandboxed commands and file tools, and never enter events, logs, transcripts, artifacts, screenshots or the clipboard.
> (6) `{env:}` and `{file:}` references and `SYNT_*` variables keep working unchanged and keep their precedence. Rust still never
> writes `auth.json`.
>
> **Amendment 1, extension for MCP servers (settings slice 5, 2026-11-30).** The same store also holds tokens the person pastes for
> their own MCP servers (`mcp/<server>/env/<VAR>`, `mcp/<server>/header/<Name>`). Only the desktop Settings writes them, in process,
> after showing what the server runs or calls; no engine method, tool, hook or project file does. Each is bound to the server name and
> a digest of transport, command, arguments, URL and plain env and headers, and is given only to that definition of the user file, as
> environment or header, never in arguments and never to a project definition. A stdio server given one runs in an empty private
> folder, with a PATH of absolute folders outside the workspace, and does not start when its program or a path argument lies inside
> the workspace. A server whose value cannot be registered with the redactor does not start.

Implementation notes (slice 1, where the code is narrower or differs from the text above):
- The desktop runs local sessions in its own process (`desktop.md` section 1), so in local mode it calls the functions behind
  `secret.set` / `secret.delete` in-process and reads the store itself (to send a key, to mask keys, and to reveal one to the
  person). The readers of the store are therefore the desktop app and `synt`.
- No protocol method returns a value: there is no `secret.reveal`. The WSL view shows the last four characters only. The
  protocol methods `secret.set` / `secret.delete` serve the WSL engine; `secret.set` carries the provider form and stores nothing
  unless that form can be saved. The permission engine denies, in every mode and whatever the rules, an agent command that starts
  `synt engine` (judged on the command text).
- Every saved key (index entries and the user config's references) is read at session start, and again when the index changes,
  and registered with the session redactor; those values are never used for a request. A key that cannot be read is named in a
  warning and only the built-in patterns apply to it.
- `{secret:}` resolves for `apiKey`, `authToken` and header values (`headers.<Name>`). A name is `provider/<id>/apiKey` or
  `provider/<id>/header/<Name>` (`A-Za-z0-9._/-`). Loading reads no value: a header value is read, with the same binding check,
  where a provider client is built (`with_saved_headers`); one that cannot be used is an error, and a client built without it
  is refused. A layer that sets `headers` replaces the saved ones too; a `SYNT_CUSTOM_HEADERS` value of the same name wins.
- Import (desktop only, no protocol method): an `{env:}` / `{file:}` key or an `auth.json` entry is copied into the saved keys,
  bound to the provider's address, after a dialog that names the source and the host; the source is not changed. An `auth.json`
  token keeps being sent as Bearer (`authHeader: "bearer"`).
- `fallbackReprobeMinutes` of the user file is now read (it was dropped by the loader before).
- The binding is checked when the credential is used (`synthesis_config::try_credential`), against the provider as every layer and
  `SYNT_BASE_URL` leave it. A saved key that cannot be used is an error: `auth.json` is not sent in its place. A saved key never
  changes the protocol (an `sk-ant-` prefix does not).

## Open
- Project `.synt/config.json` is read from cwd, but `.synt/settings.json` from the project root: keep the inconsistency or unify after cutover?
- ~~Read `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`?~~ Resolved by the product owner: no. Synthesis's own settings and API keys come from `SYNT_*` variables only; it never reads another product's prefix (`ANTHROPIC_*`, `OPENAI_*`, `CLAUDE_*`, `CODEX_*`, ...). Clarified by the product owner: generic standardized variables (proxy, TLS CA, terminal, platform, locale) MUST be honoured per their own standards. The full list is in CLAUDE.md; all reads go through the injectable `Env`.

## 9. Security amendments (post-review, supersede the Node-parity text above)
- **Child env is an allowlist.** `synthesis_config::Env::child_env()` is the only way to build a child process environment (Bash, hooks, MCP stdio): PATH/HOME/USERPROFILE/TMPDIR/TEMP/SystemRoot/ComSpec/PATHEXT/TERM/COLORTERM/NO_COLOR/LANG/`LC_*`/`XDG_*`/proxy vars/`SSL_CERT_*`/`CI` and non-secret-shaped `SYNT_*` names. `{env:NAME}` and explicit per-server env maps are the only opt-ins. The §4 denylist (`without_secrets`) is deprecated.
- **Project config is untrusted** (`ProjectTrust::Untrusted` by default). A project `.synt/config.json` may set model/small model/aliases/maxTokens/profiles and provider display fields, but NOT `baseURL`, `apiKey`, `authToken`, `authHeader`, `headers`, `options`, `mcp`, `mcpServers`, `projects`, `claude`. `{file:}` substitution is never read from the project layer. Dropped fields yield value-free warnings.
- **Settings:** project hooks and project `allow` rules are ignored unless the caller passes `ProjectTrust::Trusted`; untrusted project settings may only add `deny`/`ask` rules.
- **Redaction:** `Debug` of `Provider`/`Env`/`Config` never prints key material; `mask` shows 4+4 characters only for keys of 16+ characters.
