# Spec: Settings UI for every setting, and API keys saved from Settings (desktop) — draft 0.1

Status: draft for owner review (2026-11-29). Amends ADR-011 (section 3.10). Builds on `docs/specs/desktop.md` §6 (Settings popup,
Providers tab), `docs/specs/config.md` §5, §8, §9 (credential resolution and policy) and `crates/synthesis-settings-ui`.

Owner requirement (2026-11-29, translated): "A desktop app must not require config files or JSON editing; no app works like that.
Goal: bring ALL settings into the Settings screen, including pasting API keys, masked as *** with an icon to reveal the raw value.
Look at how Claude Desktop stores and handles credentials in developer mode with a custom gateway (third-party inference)."

Labels used below: **[fact]** = read in this repo's code or docs (file:line given) or in a cited official page; **[inference]** =
my reading, not stated anywhere; **[assumption]** = a premise the design relies on that nobody has checked; **[unverified]** = must
be run on a real machine before it counts.

## 0. Problem and non-negotiables

Today the desktop Settings popup edits 64 of the 82 `settings.json` keys it knows, shows 18 others read-only ("edit settings.json by
hand"), knows nothing about 21 more keys the engine reads, and edits only custom providers in `synt.json`. A credential can only be
an `{env:NAME}` or `{file:path}` reference (`crates/synthesis-app/src/provider_cfg.rs:1-4`, `:246-299`); a pasted key is refused
on purpose ("never type a key here", `provider_cfg.rs:283`). The built-in `anthropic` and `openai` providers cannot be configured in
the form at all (`provider_cfg.rs:77-82`). On macOS a `.app` started from the Dock or Finder does not get the variables of the
person's shell profile **[fact, well-known launchd behaviour; not re-tested here]**, so `{env:}` is the wrong tool for a GUI user.

Non-negotiables:
1. API keys only (ADR-011 stays): no OAuth or subscription login, no reuse of another tool's tokens, only `SYNT_*` variables.
2. A key is written only by an explicit action of the person in Settings. Never by the model, a tool, a hook, an MCP server, a
   project file, a peer, or the orchestrator.
3. A saved key is only ever sent to the provider and base URL it was saved for.
4. A key never reaches an LLM, an event, a transcript, a log, a crash report, a screenshot or the clipboard.
5. The CLI `synt` reads the same saved key; `{env:}` and `{file:}` keep working unchanged.
6. macOS, Linux and Windows (and the WSL engine) all work; where no secure store exists, the person is told and must agree.
7. The Rust core owns it (ADR-010); no Electron, no Tauri, no new non-Rust sidecar.

## 1. Research: how Claude Desktop (third-party inference) and comparable apps handle the gateway credential

### 1.1 Claude Desktop on 3P — documented facts

Sources: [in-app configuration](https://claude.com/docs/third-party/claude-desktop/in-app-configuration),
[gateway](https://claude.com/docs/third-party/claude-desktop/gateway),
[user identity and local data](https://claude.com/docs/third-party/claude-desktop/data-storage) (all fetched 2026-11-29).

- **Developer mode.** "Help → Troubleshooting → Enable Developer Mode, then Developer → Configure Third-Party Inference…". Turned
  off by setting `"allowDevTools": false` in the developer config file; `developerModeEnabled: false` in managed config hides it.
- **Form, not JSON.** The in-app window "validates values as you enter them, shows exactly which fields your inference provider
  requires", has a **Test connection** button, and writes the configuration on **Apply Changes** ("to this device only and
  relaunch into it"). It can export `.mobileconfig`, `.reg`, ADMX, a profile manifest, JSON, and a firewall allowlist.
- **Gateway keys.** `inferenceProvider: "gateway"`, `inferenceGatewayBaseUrl` ("without `/v1` at the end, because the app adds
  `/v1/messages`"), `inferenceGatewayApiKey`, `inferenceGatewayAuthScheme` = `bearer` (default) or `x-api-key`. Credential kinds:
  **Static API key**, **Interactive sign-in** (OIDC), **Helper script** (`inferenceCredentialHelper`, "an executable that prints the
  gateway credential to stdout at runtime"; output "held in memory for `inferenceCredentialHelperTtlSec` seconds").
- **Where the key is stored.** Locally authored configuration lives in `configLibrary/<id>.json` with `_meta.json`; "API keys in
  these files are encrypted where the app can use the device's secure storage". Credentials section: "stored in the
  `configLibrary/` files, encrypted with the operating system's secure storage where the app can use it (Keychain on macOS, DPAPI on
  Windows, GNOME Keyring or KWallet on Linux). Requires Claude Desktop 4.4212.0 or later" ("Before Claude Desktop 4.4212.0, the
  files held the key unencrypted").
- **Managed configuration** keys such as `inferenceGatewayApiKey` are "read from the OS preference store or registry at launch and
  held in memory".
- **No secure store.** "Devices with no secure storage that the app can use, such as Linux without GNOME Keyring or KWallet: the key
  stays unencrypted, and the configuration window shows **This key is saved unencrypted on this computer.** under the key". A key
  entered while secure storage is temporarily unavailable is saved unencrypted and encrypted at the next launch where it is.
- **Bound to the OS account.** "An encrypted API key can be decrypted only through the secure storage of the OS user account that
  saved it"; copying `configLibrary/` to another device or account gives the banner "Claude can't read your saved key". Listed
  causes include "The **Claude Safe Storage** item is removed from the macOS keychain", a GNOME/KDE switch on Linux, a Windows
  profile without its DPAPI keys, and a dismissed macOS keychain prompt ("Have the user restart the app, and enter their password or
  click **Allow** if macOS asks").
- **Exports.** "The exported file holds your API key in plain text, so handle it as you handle the key."
- **Directory permissions.** "On macOS and Linux, the app creates the directory with owner-only permissions." Other app data is not
  encrypted; "protection at rest ... depends on the device's full-disk encryption".
- **Claude Code's own store** (as described on the same page, for secret plugin settings): "Linux, and Windows by default: an
  unencrypted file; macOS: the login keychain, or that file if the keychain rejects the write".

**Not documented** (searched the three pages; not found): whether the key field is masked and has a reveal control; whether logs,
crash reports or OpenTelemetry exports redact the key; whether a changed base URL invalidates a saved key; the keychain ACL used.

**[inference]** The keychain item name "Claude Safe Storage", the DPAPI / GNOME Keyring / KWallet list and the "encrypted text in a
JSON file" layout match Electron's `safeStorage` (one OS-store item holds a data key; the app encrypts values with it and keeps the
ciphertext in its own files). Anthropic does not say so.

### 1.2 Electron safeStorage and OS stores — documented facts

Source: [Electron safeStorage](https://www.electronjs.org/docs/latest/api/safe-storage).
- macOS: Keychain, "prevents other applications from loading them without user override". Without a consistent code signature,
  Keychain may prompt again after updates.
- Windows: DPAPI protects against other users "but not from other apps running in the same userspace".
- Linux: kwallet / kwallet5 / kwallet6 / gnome-libsecret; with no store the backend is `basic_text`: data "encrypted via hardcoded
  plaintext password", i.e. unprotected. "The security semantics ... vary between window managers and secret stores."

Takeaway: every mainstream desktop app puts the key in the OS store when there is one, falls back to a plain file when there is
not, and says so. None of the stores protects against a program running as the same user on Windows or Linux; macOS Keychain does
(per-app ACL), at the price of prompts.

### 1.3 Rust crate for the OS store — checked on 2026-11-29

| Crate | Version / date | What | Status |
|---|---|---|---|
| `keyring-core` | 1.1.0, 2026-11-20 | API (entries, default store); Rust 2024; MIT/Apache | verified to exist and be maintained ([lib.rs](https://lib.rs/crates/keyring-core)); API names **unverified**, read docs.rs before coding |
| `apple-native-keyring-store` | 1.0.3, 2026-11-22 | macOS Keychain over `security-framework` ^3.7; module `keychain` for apps "not code-signed by a provisioning profile", `protected` needs a signed app (`-34018` otherwise) | verified ([lib.rs](https://lib.rs/crates/apple-native-keyring-store)); use `keychain` |
| `windows-native-keyring-store` | 1.1.0, 2026-05-24 | Windows Credential Manager; same entry from two threads is not reliably ordered; default `search` feature pulls `regex` | verified ([lib.rs](https://lib.rs/crates/windows-native-keyring-store)); disable default features |
| `zbus-secret-service-keyring-store` | 1.0.1, 2026-08-15 | Secret Service over pure-Rust `zbus` ^5; feature `crypto-rust` for apps without an async runtime in the call | verified ([lib.rs](https://lib.rs/crates/zbus-secret-service-keyring-store)); behaviour with no D-Bus/locked collection **unverified** |
| `keyring` | 4.2.0, 2026-08-29 | v1-compatible wrapper; advises new apps to depend on `keyring-core` + stores | verified ([lib.rs](https://lib.rs/crates/keyring)); not used |

Already in `Cargo.lock` **[fact]**: `security-framework 3.7.0`, `zbus 5.19.0`, `windows-sys`, `zeroize 1.9.1`, so the dependency tree
grows little. `docs/research/crates.md:25` lists `keyring` as "not needed (ADR-011)"; update it with this table.
Not used: `linux-keyutils-keyring-store` (kernel keyring, lost at reboot), `dbus-secret-service-keyring-store` (needs C libdbus).

## 2. Inventory: every setting the desktop or the engine reads

Security class: **P** presentation; **B** behaviour or budget; **W** widens what the agent may do, read or send; **X** runs
commands with the person's rights; **C** credential or credential reference. "Today" = `crates/synthesis-settings-ui/src/schema.rs`
(Yes / Confirm = editable, RO = shown read-only, — = not in the schema). Scope: U = user file only, UM = user + managed,
L = layered (project only when trusted), T = tighten (untrusted project may add), Cfg = `synt.json`, Env = environment.

### 2.1 `settings.json` keys in the schema

| Key | Read in | Today | Proposed control | Scope | Class |
|---|---|---|---|---|---|
| `synt.memory.enabled`, `.daily_budget_usd`, `.disabled_workspaces` | `synthesis-app/src/memcmd.rs:43` | Yes | switch, number, list | U (project may turn off) | B |
| `synt.memory.reflection` | `memcmd.rs:50` | Confirm | switch + confirm | U | W |
| `synt.images.retentionDays` | `synthesis-app/src/ctx.rs:856-868` | Yes | number | U | B |
| `synt.budget.max_turns`, `.max_tool_calls`, `.max_verify_attempts` | `synthesis-settings/src/lib.rs:1370-1375` | Yes | number | L | B |
| `synt.verification.max_attempts` | `lib.rs:1376` | Yes | number | L | B |
| `synt.verification.inferred_only` | `lib.rs:1376` | Confirm | select + confirm | L | W |
| `synt.verification.checks` | `lib.rs:1376` | **RO** | command list editor (sec. 4.7) | L | X |
| `synt.context.auto_compact`, `.auto_compact_threshold` | `synthesis-harness/src/harness.rs:133` | Yes | switch, slider | U | B |
| `synt.shell.user_commands_model_turn` | `harness.rs:214` | Yes | switch | U | B |
| `synt.shell.user_commands_unsandboxed` | `harness.rs:214` | Confirm | switch + confirm | U | W |
| `synt.sandbox.wsl.hide_windows_drives` | `lib.rs:1295` | Confirm | switch + confirm | UM | W |
| `synt.secrets.deny` | `lib.rs:1172` | Yes | list | T | B (tightens) |
| `synt.sandbox.network.allowedHosts` | `lib.rs:1336` | Yes | list | UM | W |
| `synt.sandbox.limits.{fileSizeMiB,memoryMiB,diskQuotaMiB,tasks,openFiles,processes,cpuSeconds}` (7) | `lib.rs:1313` | Yes | number | UM | B |
| `synt.modelInfo.fetch` | `lib.rs:1281` | Yes | switch | U | B |
| `synt.compat.write_node_transcripts` | `lib.rs:1379` | Yes | switch | L | B |
| `synt.browser.login_timeout_sec`, `.headed` | `lib.rs:1253` | Yes | number, switch | U | B |
| `synt.browser.screenshots` | `lib.rs:1262` | Yes | select | UM | W |
| `synt.browser.allow_unsandboxed` | `lib.rs:1253` | **RO** | switch + confirm | U | W |
| `synt.browser.secrets` | `lib.rs:1253`, `synthesis-browser/src/secret.rs` | **RO** | secret editor: name, origins, field kind, masked value (slice 7) | U | C |
| `synt.browser.profiles`, `.approved` | `lib.rs:1253` | **RO** | profile editor (allow_domains list); pre-approval list | U | W |
| `synt.pricing` | `synthesis-app/src/run.rs:743` | **RO** | table editor per provider/model | U | B |
| `env` | `lib.rs:1131` | **RO** | name/value table; secret-shaped names refused (loader rule kept) | L | W |
| `permissions.defaultMode` | settings loader | Confirm | select + confirm | T | W |
| `permissions.blockReadsOutsideWorkingDirectories` | `lib.rs:1033` | Confirm | switch + confirm | U | W |
| `permissions.allow` | settings loader | **RO** | rule editor + confirm (sec. 4.5) | L | W |
| `permissions.deny`, `permissions.ask` | settings loader | **RO** | rule editor, no confirm (tightens) | T | B |
| `permissions.additionalDirectories` | settings loader | **RO** | folder picker list + confirm | L | W |
| `autoMode` (environment, allow, soft_deny, hard_deny, classifyAllShell, useAutoModeDuringPlan, model) | `lib.rs:1150` | **RO** | form: lists, switches, model picker; confirm | U | W |
| `hooks` | `lib.rs:1042` | **RO** | hook editor (sec. 4.6) + confirm | L | X |
| `disableAllHooks` | `lib.rs:1053` | Confirm | switch + confirm | L | W |
| `synt.mcp.toolSearch` | `synthesis-harness` (`ToolSearchMode`) | Yes | select | U | B |
| `synt.mcp.env_passthrough` | `synthesis-app/src/mcp.rs:382` area | **RO** | list + confirm | U | W |
| `synt.mcp.servers.<name>.{write_tools,read_tools}` | `mcp.rs:382-384` | **RO** | per-server tool lists in MCP editor; `read_tools` confirm | U | W |
| `enabledMcpjsonServers`, `enableAllProjectMcpServers` | `lib.rs:1086-1096` | **RO** | per-server approve button with hash shown; "all" switch + confirm | L | X |
| `disabledMcpjsonServers` | `lib.rs:1082` | Yes | list | T | B |
| `synt.peers` (enabled, allow, deny, initiate, answer, confirm_replies, max_hops, max_cost_usd, resume_offline, max_rounds, thread_idle_min, max_threads, notify_wait_max_s, accept_notify, accept_delegation, delegation_*, share_commands) | `lib.rs:1245`, `synthesis-peers/src/lib.rs:253-284` | **RO** (one object) | form, one control per key; `enabled`, `accept_delegation`, `share_commands` confirm | U | W |
| `synt.desktop.wsl.enabled`, `.distro`, `synt.desktop.max_cost_usd`, `.no_cost_cap` | `apps/desktop/src/wsl.rs:381-393` | Yes | switch, text, number, switch | UM | B/W |
| `synt.orchestrator.enabled`, `.max_turns`, `.max_tokens` | `lib.rs:1359` | Confirm / Yes | switch + notice, numbers | UM | W/B |
| `synt.tui.opacity`, `.blur`, `synt.desktop.material` | `lib.rs:1492`, `apps/desktop/src/superagent/material.rs:131` | Yes | slider, switch, select | U | P |
| `synt.desktop.sessions.warn_at` | `apps/desktop/src/session_warn.rs:14` | Yes | number | U | P |
| `synt.tui.{logo,show_thinking,verbose,diffs_expanded,queue_indicators,motion,mouse_capture,copy_on_select,focus_mode,header,footer}` (11) | `lib.rs:1492` | Yes | switch / select | U | P |
| `synt.tui.panels.*` (8) | `lib.rs:1394` | Yes | switch | U | P |

### 2.2 `settings.json` keys the engine reads that the schema does not know

| Key | Read in | Today | Proposed control | Scope | Class |
|---|---|---|---|---|---|
| `synt.orchestrator.{max_parallel_workers, max_attempts_per_work_item, max_cost_usd, attempt.max_cost_usd, attempt.max_wall_secs, worktree_retention_days, decision_expiry_hours, idle_exit_minutes, planner}` (9) | `synthesis-settings/src/lib.rs:185-198` | — | numbers; `planner` select | UM | B |
| `synt.conductor.{model, max_cost_usd, session_max_cost_usd, max_sessions, confirm}` (5) | `synthesis-app/src/conductor/config.rs:92-131` | — | model picker, numbers, "auto-confirm" checklist (never `message_worker`/`close`) | per loader | B/W |
| `synt.notify.{kind, command, timeout_secs, network, include_text}` (5) | `synthesis-app/src/notify.rs:84-112` | — | select, command field + confirm, number, switch, switch | per loader | X |
| `synt.worktree.{gitPath, submodules}` (2) | `synthesis-app/src/wt.rs:118,158` | — | file picker, switch | UM | X/B |

`synt.cli.*` (the terminal app's own section, `lib.rs:1452`) stays out of the desktop by owner decision 2026-11-11; `/config`
edits it. `synt.version` is internal.

### 2.3 `synt.json` (config.json/v1, `synthesis-config/src/schema.rs:12-40`) and `state.json`

| Key | Today | Proposed control | Class |
|---|---|---|---|
| `providers.<custom id>` (type, baseURL, headers, models, discover, noAuth, options) | Yes (Providers tab; refs only) | provider editor (sec. 4.3), key pasted and saved (sec. 3) | C/W |
| `providers.anthropic`, `providers.openai` (key; vendor URL) | **no** (id refused, `provider_cfg.rs:77`) | "Anthropic" and "OpenAI" cards: masked key field only, URL fixed | C |
| `apiKey` / `authToken` / header values | refs only, typed | masked paste field; `{env:}`/`{file:}` under "Advanced reference" | C |
| `authHeader` | no | select: Bearer / x-api-key (as Claude Desktop) | C |
| `model` (default), `smallModel` | no (TUI `/model` writes `state.json`) | model pickers | B |
| `aliases` | no | table alias -> provider/model | B |
| `maxTokens` | no | number | B |
| `profiles` | no | named sets (model, small model, effort) | B |
| `fallback` (<= 4), `fallbackReprobeMinutes` | no (`run.rs:1288`, `:1324`) | ordered list of provider/model; number | B |
| `mcpServers` / `mcp` (user) | add + remove only (`desktop.md` §6) | MCP editor: edit, enable, env/headers with saved secrets | X/C |
| `projects.<path>.mcpServers` | no | listed under the project in MCP editor | X |
| `claude.readUserConfig` | no | switch + confirm ("reads ~/.claude files") | W |
| `state.json` `model`, `effort`, `autocompact` | TUI commands | shown in Models section; edited where they are today | B |

### 2.4 Environment-only and file-only

| Item | Read in | Today | Proposal |
|---|---|---|---|
| `SYNT_PROVIDER`, `SYNT_API_KEY`, `SYNT_AUTH_TOKEN`, `SYNT_BASE_URL`, `SYNT_CUSTOM_HEADERS`, `SYNT_MODEL`, `SYNT_SMALL_MODEL`, `SYNT_DEFAULT_<ALIAS>_MODEL` | `synthesis-config/src/config.rs:422-546`, `auth.rs:58-71` | overrides only | keep as overrides (they win, `config.md` §5); Settings shows "overridden by SYNT_X in the environment" on the affected row (exists for keys: `KeyStatus`, `settings_view/model.rs:296`) |
| `SYNT_BROWSER_PATH` | `synthesis-browser/src/discover.rs:85` | env only | open question Q4 |
| `SYNT_HOME` | `config.rs:30` | env only | by design (it decides where settings live) |
| `SYNT_COLOR`, `SYNT_HYPERLINKS`, `SYNT_MOUSE_DEBUG`, `SYNT_PERF`, `SYNT_TRACE_UI`, `SYNT_REQUIRE_BWRAP` | CLI UI / desktop / sandbox | env only | out of scope: terminal or developer switches |
| legacy `auth.json` | `auth.rs:103` | read-only | unchanged; `synt doctor` offers "import into the saved keys" (sec. 3.8) |
| `AGENTS.md` files, `skills/`, `agents/`, `commands/` | context loader | listed (`settings_view/model.rs:1954` test) | list + "Open in editor" / "Reveal in folder"; no in-app text editor |
| managed `managed-settings.json` | settings loader | locks rows | never edited by the app (organisation owns it) |
| project `.mcp.json`, `.synt/settings*.json` | loaders | trust/approval | edited by the repository; Settings approves or disables only |
| trust store | `synthesis-session/src/trust.rs` | revoke (`model.rs:993`) | unchanged |

### 2.5 Gap counts

| Gap | Count |
|---|---|
| Schema keys shown read-only ("edit settings.json by hand") | 18 of 82 |
| Keys read by the engine, missing from the schema | 21 (orchestrator 9, conductor 5, notify 5, worktree 2) |
| `synt.json` items with no control (built-in provider keys 2, default model, small model, aliases, maxTokens, profiles, fallback, fallbackReprobeMinutes, authHeader, claude.readUserConfig, MCP edit/enable, project MCP list) | 13 |
| Credential inputs that only accept references (provider key, provider headers, MCP env/headers, browser secrets) | 4 |
| Env-only with no setting equivalent and in scope | 1 (`SYNT_BROWSER_PATH`) |
| **Total to close** | **57** |

## 3. Credential design

### 3.1 Options

| | A. OS store per key (`keyring-core`), file fallback on consent | B. Envelope like Electron safeStorage: one OS-store item holds a data key, AEAD ciphertext in `~/.synt/secrets/` | C. Plain 0600 file in `~/.synt/keys/`, referenced as `{file:./keys/<id>}` |
|---|---|---|---|
| New code | small store crate, 3 platform stores | A plus AEAD (new `chacha20poly1305` or similar), key rotation, format | almost none: the form writes a file; `{file:}` already works (`synthesis-config/src/secretfile.rs:185-188` allows `keys/`) |
| At rest | macOS: Keychain ACL per app; Windows: Credential Manager (DPAPI, same-user apps can read); Linux: Secret Service collection | same as A per platform | plaintext, protected by file mode and full-disk encryption only |
| macOS prompts | one per key per reading binary, again after each re-sign | one per reading binary | none |
| Headless Linux / WSL | file fallback with consent | file fallback (or `basic_text`-style fake encryption, rejected) | works |
| CLI reads it | yes (same resolver) | yes | yes, today |
| Failure modes | store locked, absent, prompt dismissed, CI without a store | A's plus a lost data key makes every value unreadable | file copied by backups, sync folders, dotfile repos |
| Matches Claude Desktop | in protection level, yes | in mechanism, yes (inferred) | it is Claude Desktop's fallback, and Claude Code's default on Linux/Windows |

**Pick A.** It meets the owner's ask (secure storage where the OS has it, like Claude Desktop), keeps the code small (no own
crypto; the number of keys is a handful, so B's single-item advantage is minor), and the file fallback C is reused as the explicit,
labelled fallback.

**Strongest reason against A:** macOS Keychain ACLs bind "Always Allow" to the code signature of the reading binary. Our builds are
ad-hoc signed **[assumption: release builds are not Developer ID signed today; check `packaging/`]**, so each update can re-prompt,
and the desktop binary, the bundled `synt` engine and a `synt` on `PATH` are three different readers. Mitigation: only one binary
ever touches the store (the bundled engine, sec. 3.4), Developer ID signing for releases (Q5), and a clear prompt text. If prompts
turn out unbearable in the slice 1 manual test on a real Mac, switch the macOS backend to B behind the same `{secret:}` reference
(the reference and the UI do not change).

### 3.2 Data model

- **Reference** in `synt.json`: `"apiKey": "{secret:NAME}"` (also `authToken`, header values; later browser and MCP values).
  Not `{keychain:}`: the value may live in the fallback file, and the name must not lie. `NAME` = `provider/<id>/apiKey`,
  `provider/<id>/header/<Header-Name>` (later `browser/<name>`, `mcp/<server>/env/<VAR>`); `[a-z0-9._/-]`, at most 128 characters.
- **Stored payload** (the OS-store secret, or the fallback file's content), JSON, at most 4096 bytes (matches
  `secretfile.rs:9 MAX_KEY_FILE`):
  `{"v":1,"secret":"<value>","bind":{"kind":"provider","id":"acme","base_url":"https://llm.example.com/v1","protocol":"anthropic"},"saved_at":"2026-11-29T10:00:00Z"}`
  `base_url` is the normalised form `validate_base_url` stores (`provider_cfg.rs:88-109`). For `anthropic` / `openai` it is the vendor URL.
- **OS-store entry**: service `Synthesis` (display text in Keychain Access / Credential Manager), account
  `<home8>/<NAME>` where `home8` = first 8 hex of sha256 of the canonical synt home, so two `SYNT_HOME`s (tests, WSL, a second
  profile) never share an entry.
- **Fallback file**: `<synt home>/secrets/<sha256(NAME)[..16]>.json`, directory 0700, file 0600 (Windows: created under the user
  profile, which already restricts it; **[unverified]** that the inherited ACL excludes other users on a shared machine).
- **Index** `<synt home>/secrets.json` (no values, 0600): `{"$schema":"secrets/v1","entries":{"provider/acme/apiKey":{"backend":"os"|"file","last4":"wxyz","saved_at":"..."}}}`.
  Used to list, show "ends in wxyz", and find orphans. The OS store is never enumerated. `last4` is only kept for values of 16+
  characters (same rule as `auth.rs:43 mask`); shorter values show nothing.

### 3.3 Resolution (engine and CLI, one code path)

`synthesis_config::substitute_string` (`synthesis-config/src/provider.rs:270`) gains a third form beside `{env:}` and `{file:}`:
1. `{secret:NAME}` from the project layer: refused like `{file:}` (`allow_file == false`), value-free warning.
2. Read the index entry; read the payload from its backend (OS store or file). Missing, unreadable, store locked or prompt
   dismissed: no value, warning `provider "acme": the saved key cannot be read (<reason>); open Settings > Providers` (no value,
   no path to a key file).
3. **Binding check** where the provider entry is normalised (base URL and protocol are known there): payload `bind.id` must equal
   the provider id, `bind.base_url` the entry's effective base URL (after `SYNT_BASE_URL`), `bind.protocol` its protocol. Any
   difference: the value is dropped, warning `provider "acme": the saved key belongs to another address; enter it again in Settings`.
4. The value then flows exactly like a `{file:}` value today: `resolve_credential` (`auth.rs:128`) -> `Resolved.secrets`
   (`run.rs:3328-3329`) -> the session `Redactor` (`run.rs:1722`), so every tool result, event, transcript row and summarizer input
   is masked before it reaches a model **[fact: existing path; add a test that a `{secret:}` value is masked in a tool result]**.
5. Precedence is unchanged (`config.md` §5): `SYNT_AUTH_TOKEN`/`SYNT_API_KEY` for `SYNT_PROVIDER` > config reference > legacy
   `auth.json`. Settings says when an env variable wins.

The store is injected (`SubstCtx` gets a `&dyn SecretRead`), so unit tests use an in-memory store and CI never touches a real
keychain. Store calls are blocking; inside tokio they run on `spawn_blocking`.

### 3.4 Who may write

- Only two methods write: `secret.set {name, value, bind}` and `secret.delete {name}` on the engine's stdio protocol
  (`synthesis-app/src/proto.rs`, beside `provider.save` at `:264`), handled in `engine_ops.rs`. Both are registered only on the
  stdio owner channel (the desktop that spawned the engine), never on peer sockets, the orchestrator endpoint
  (`orch_endpoint.rs`), MCP, hooks or any tool. A test asserts the method table of each endpoint.
- The desktop calls them only from a click on Save / Replace / Delete in Settings. In local mode the desktop starts a short-lived
  bundled engine for it, the same mechanism the WSL provider sink uses (`settings_view/model.rs:99-140`), so **the bundled `synt` is
  the only binary that writes or reads the store** (one Keychain ACL owner).
- `provider.save` writes `"{secret:provider/<id>/apiKey}"` into `synt.json` in the same user action, after `secret.set` succeeded.
  Order: store first, then the reference; a failure of the second leaves an orphan the index reports (`synt doctor`), never a
  reference without a value.
- The model, tools, hooks, MCP servers, project files, `--settings` files, the managed file and peers cannot call these methods and
  cannot create a `{secret:}` that resolves (project layer refused; a user-file reference to a name whose binding does not match is
  dropped).
- No CLI writer in this spec (Q1). `synt auth status` and `synt doctor` read only.

**As built (slice 1, after security review, 2026-11-30).** This replaces what 3.1, 3.4, 3.5, 3.7 and the diagram say otherwise:
the desktop app runs local sessions in-process and therefore reads and writes the store itself (the bundled `synt` is not the only
reader); there is no `secret.reveal` method (the local app reveals in-process, the WSL view shows the last four characters only);
`secret.set` carries the provider form and stores nothing unless it can be saved; an agent command that starts `synt engine` is
denied in every mode; every saved key is registered with the session redactor.

### 3.5 Masking, reveal, memory

- Field: `gpui-base` input with `masked(true)` (`crates/gpui-base/src/input/base/mod.rs:62`); copy and cut are already disabled
  while masked (test `test_masked_input_disables_the_copy_context_menu_items`, `input/base/state.rs:8052`). Paste is allowed.
- Saved key, not revealed: a fixed 12-bullet placeholder (`••••••••••••`, the length is not shown) and "ends in wxyz".
- Reveal (eye icon): for the text being typed, toggles `set_masked(false)`; for a saved key, calls `secret.reveal {name}` on the
  stdio owner channel (same restriction as 3.4), shows the value in a non-selectable label, auto-hides after 20 s, on blur, on
  window hide, on closing Settings, and when a screenshot or screen capture is started by the app. No copy button (decision; a
  person who needs it elsewhere pastes the original).
- Trimmed on paste (surrounding whitespace and one trailing newline); refused with a value-free message when it contains a control
  character, is empty, or exceeds 4096 bytes.
- The value lives in a `SecretText(Zeroizing<String>)` (zeroize 1.9.1 is in the lock) whose `Debug`/`Display` print `***`; the
  draft struct (`provider_cfg::Draft`) never holds it. The input buffer is cleared right after Save and on close. Limit: GPUI's own
  text rope and the protocol frame buffers are not zeroized **[fact: no zeroize in gpui-base; accepted, documented]**.
- Never rendered into: events, transcripts, the TUI view, `SYNT_TRACE_UI` traces (params of `secret.*` are replaced by
  `{"redacted":true}` in the trace writer), panic messages (no `unwrap` on payload parsing; errors name the entry, not the value),
  desktop design-test shots (fixtures never set the revealed state; a shot test asserts bullets).

### 3.6 Sandbox and tool deny paths

- Add `secrets`, `secrets.json` and `keys` to `synthesis_state_paths` (`crates/synthesis-sandbox/src/lib.rs:596-616`): hidden from
  sandboxed commands, Read/Grep/Glob and writes. `keys/` is missing there today **[fact]** although the form steers users to it.
- Built-in Bash rules (`ask`, never auto-approved in any mode): `security find-generic-password|find-internet-password|dump-keychain`,
  `secret-tool lookup|search`, `cmdkey /list`, PowerShell `Get-StoredCredential`, `keyring get`. They catch the obvious prompt
  injection; they are not a boundary.
- **[unverified, needs a probe]** macOS: can the Seatbelt profile deny `mach-lookup` of the Security server for sandboxed commands
  without breaking TLS in `curl`/`git`? Linux: does the bubblewrap profile already hide the D-Bus session bus socket (which would
  block Secret Service reads)? Windows: no isolation from Credential Manager for same-user processes (documented DPAPI property).
- The real guarantee for the model path is the redactor (3.3 step 4): even a value read by a command is masked in its output.

### 3.7 Custom gateway, Test connection

- Fields: name, protocol (Anthropic Messages / OpenAI-compatible), base URL, auth scheme (`Bearer` / `x-api-key`, maps to
  `authHeader`), API key (masked), optional headers (value masked per header, saved as `{secret:provider/<id>/header/<Name>}`;
  slice 3), models (discover or list).
- URL validation is the existing one: https, http only for localhost / 127.0.0.0/8 / [::1], no userinfo, query or fragment
  (`provider_cfg.rs:88-109`); private, link-local and metadata IPs get a warning (`:113-120`). Shown inline while typing.
  Hint under the field, like Claude Desktop: "Base URL as your gateway documents it; Synthesis adds `/v1/messages`" (**[assumption]**
  the Anthropic adapter appends `/v1/messages` to the base URL; check `synthesis-providers` before writing the hint).
- Changing base URL, protocol or name of a provider with a saved key clears the key field and says "A saved key is only sent to the
  address it was saved for. Enter the key again." Save is refused until it is entered (or the key is removed).
- Test connection: the existing flow (`settings_view/model.rs:1117-1177`: pre-flight text, hash check on the worker, `synt models
  --refresh` call, 30 s). A `{secret:}` bound to the shown URL needs no extra click (the binding is the confirmation); `{env:}` /
  `{file:}` keep their click-through. "Save and test" is one button. Redirects are never followed by provider calls
  (`crates/synthesis-providers/src/http.rs:80-81`, `Policy::none()`), so `x-api-key`, which reqwest would not strip on a
  cross-host redirect, cannot leak; keep a test for it. Result text is sanitised and value-free (exists).

### 3.8 Import, rotate, delete

- **Import** (per provider row with an `{env:}` or `{file:}` key, and one row for a legacy `auth.json` entry): "Save into secure
  storage". The engine resolves the value where it runs, stores it bound to the current URL, rewrites the reference to `{secret:}`.
  The variable or file is left alone; the dialog says so and tells the person to remove it. If the engine does not see the
  variable (typical on macOS GUI launch), the row says "not set in the app's environment; paste the key instead".
- **Rotate**: "Replace key" = paste and Save; same entry overwritten, `saved_at` updated. No history kept.
- **Delete**: removes the store entry, the index entry, and the reference (provider then shows "no key"). Removing a provider asks
  "Also delete its saved key" (default on).
- **Fallback consent**: when the OS store is unavailable at Save, a dialog: "No secure storage is available on this computer
  (<reason>). Save the key unencrypted in your Synthesis folder? Programs running as you can read it." Buttons: Save unencrypted /
  Cancel. Never a silent fallback. The field then shows "Saved unencrypted on this computer" (Claude Desktop's wording). When the OS
  store becomes available later, the row offers "Move to secure storage" (no automatic move: a store that comes and goes would
  otherwise flip-flop).

### 3.9 CLI and `synt doctor`

- `synt` (CLI, `synt run`, engine) resolves `{secret:}` exactly as 3.3. A CLI on `PATH` that is not the bundled binary may get one
  macOS prompt per update **[unverified]**. Under `synt run` with no GUI session, a prompt cannot be answered: the read fails with
  "the saved key needs approval in a desktop session, or use SYNT_API_KEY" **[unverified behaviour of Security framework over SSH]**.
- `synt auth status`: source `saved key (macOS Keychain)` / `(Windows Credential Manager)` / `(Secret Service)` / `(unencrypted
  file)`, masked value (`auth.rs:43`), binding URL, `saved_at`.
- `synt doctor`: which backend is usable and why not; each `{secret:}` reference resolvable and its binding matching; orphans in
  the index or store; fallback files with mode wider than 0600; keys still in `{env:}`/`{file:}`/`auth.json` with the hint to
  import in Settings; never a value, never a path's content.

### 3.10 ADR-011 amendment (exact text to append to ADR-011 and to `config.md` §8)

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

## 4. UI design

### 4.1 Information architecture

The popup grows to at most 960 x 720 (16 px margin kept) with a left section list instead of the tab strip (Q2). Search stays at
the top and filters rows of every section (`settings_view/model.rs:381 matches` extended to labels, keys and help of the new editors).

| Section | Contents |
|---|---|
| Models & providers | Anthropic, OpenAI, custom providers (sec. 4.3); default model, small model, aliases, profiles, maxTokens, fallback chain, model info fetch, prices |
| Permissions | default mode, allow / ask / deny rules, additional directories, block reads outside, auto mode |
| Sandbox & network | allowed hosts, resource limits, WSL drive hiding, extra secret paths, command environment (`env`) |
| Hooks | hooks per event, disable all hooks |
| MCP | servers (user and per project), approvals, disabled list, tool search, env passthrough, read/write tool lists |
| Memory | memory, reflection, budget, excluded workspaces, image retention |
| Execution | budgets, verification (incl. required checks), context compaction, `!` commands, worktree (git path, submodules), Node transcripts |
| Browser | headed, screenshots, unsandboxed, login timeout, saved logins (secrets), profiles, pre-approvals |
| Super Agent | orchestrator switch and limits, conductor (model, costs, sessions, auto-confirm) |
| Sessions & peers | session warning, peers |
| Notifications | notify kind, command, timeout, network, include text |
| Interface, Appearance | as today |
| Instructions & skills | AGENTS.md files, skills, agents, commands: lists with Open / Reveal |
| Advanced | Open settings.json / synt.json in the default editor, Reveal folder, Run doctor, WSL |

### 4.2 Rows, validation, errors (unchanged rules, extended)

Every control writes through one store: `SettingsStore::set/set_confirmed/unset` for `settings.json`, `provider_cfg` / `mcp`
functions for `synt.json`, `secret.*` for keys. Each row keeps origin, default, reset, "applies now / next session", managed lock
(`store.rs:225`). Validation runs on change (kind check `schema.rs:582`, then the loader's own validators `store.rs:286`); the
error is under the field, names the field, never echoes a refused value (`store.rs:230-234` credential-literal guard stays for every
non-secret field). Rows that widen (class W/X) keep `Edit::Confirm` with the reason; the 18 RO rows become `Confirm`, none `Yes`.
Lists use add / remove / reorder, not text areas.

### 4.3 Provider editor

Card per provider: status dot (key saved / missing / overridden by `SYNT_*` / binding mismatch / unencrypted), host, model count,
Test, Edit, Remove. Editor fields as 3.7; "Advanced: use a reference instead" reveals the old `{env:}` / `{file:}` field (kept for
WSL and power users). Built-in Anthropic / OpenAI cards show the key field and "Use the official address" (read-only URL). Model
list: discover button (calls `/v1/models`, existing refresh), or rows (id, display name, context, max output, effort) instead of
today's `id | name | ...` text lines (`settings_view/mod.rs:282`).

### 4.4 MCP editor

List of servers (user, then per trusted project), each: transport (stdio / http / sse), command + args or URL, enabled switch, env
table and headers (values masked, saved as `{secret:mcp/<server>/...}` bound to server name and command/URL hash; slice 5), write /
read tool lists, status from the running session. Project servers: Approve shows `NAME@HASH` like `--approve-mcp`; approval needs
confirm (class X).

### 4.5 Permission rules editor

Three lists (allow, ask, deny) of rows `Tool(pattern)` with a tool select (Bash, Read, Edit, Write, WebFetch, `mcp__server__tool`,
...) and a pattern field; each row validated by the `synthesis-permissions` rule parser (the follow-up `desktop.md:488` names).
Deny/ask: plain add. Allow: confirm naming what runs without asking. Shows rules from other layers read-only with their origin.

### 4.6 Hooks editor

Per event (PreToolUse, PostToolUse, UserPromptSubmit, PreCompact, Stop, ...): groups with matcher and commands, timeout. Add / edit
needs confirm ("runs with your rights on every <event>"). Project hooks shown with origin, read-only.

### 4.7 Verification checks, notify command, worktree git path

Command fields (class X) use the same confirm. `synt.verification.checks`: rows `{id, text, command}`.

### 4.8 Escape hatch

"Advanced > Open settings.json" opens the file in the default editor; the popup reloads on focus (`SettingsStore::reload`). It is
optional; nothing in this spec requires it.

**As built (slices 2 and 3, 2026-11-30).** Narrower or different from the text above:
- Sections without settings yet (Notifications) are not listed. Keys of later slices stay read-only rows in their section.
- Import runs only in the desktop process (no engine method), so it is not offered in WSL mode. A custom entry must name its
  protocol; a literal key in `synt.json` is not imported (that would remove the source). "Delete all saved keys" is not built.
- Profiles are `{candidates: [...]}` as `config.json/v1` allows (no small model or effort), and the engine does not read them.
- `synt.pricing` edits the four per-token prices; long-context fields written by hand are kept.
- One pasted secret per Save; the provider's `Models` list stays a text area (rows are not built).

## 5. Phased plan (one PR per slice)

Every slice: `cargo fmt --all --check`, clippy and tests on the workspace and `-p synthesis-desktop`, 3-OS CI green; docs updated
in the same PR (`config.md`, `desktop.md` §6, `SECURITY.md`).

**Slice 1: saved keys + provider/gateway editor with masked key.** Security review: **yes** (credentials, new store, protocol).
- New crate `crates/synthesis-secrets`: `SecretRead`/`SecretWrite`, `OsStore` (`keyring-core` + `apple-native-keyring-store`
  `keychain` module, `windows-native-keyring-store` without default features, `zbus-secret-service-keyring-store` `crypto-rust`),
  `FileStore`, `MemStore` (tests), index, payload, binding check.
- `synthesis-config`: `{secret:}` in `substitute_string`, binding check in provider normalisation, project layer refusal.
- `synthesis-app`: `secret.set|delete|reveal|status` in `proto.rs` / `engine_ops.rs` (stdio owner only); `provider_cfg` accepts a
  pasted key for custom and built-in providers; `doctor.rs`, `auth status`.
- `synthesis-sandbox`: `secrets`, `secrets.json`, `keys` in `synthesis_state_paths`; built-in Bash ask rules (3.6).
- `apps/desktop/src/settings_view`: masked field, reveal, fallback dialog, URL-change re-entry, Save and test, built-in cards.
- Acceptance: (a) paste a key for a custom gateway, Save, Test connection succeeds against a local mock gateway; `synt.json` holds
  only `{secret:provider/<id>/apiKey}`; (b) `synt run` (CLI) in a new shell with no env uses the same key; (c) editing `baseURL` by
  hand makes the key unusable with the value-free warning; (d) a project `.synt/config.json` with `{secret:...}` resolves nothing;
  (e) a Bash tool that prints the key returns `[REDACTED:secret]` to the model (test with `MemStore`); (f) the key never appears in
  `synt.db`, event JSONL, `SYNT_TRACE_UI` output, or a panic message (grep test); (g) masked by default, reveal auto-hides after
  20 s, copy disabled; (h) no OS store (Linux CI): consent dialog, file 0600, "Saved unencrypted" label; (i) `secret.*` methods are
  absent from the peer and orchestrator endpoints (test); (j) manual on a real Mac, Windows and Linux desktop: save, restart, read,
  delete, prompts counted and written into the PR **[unverified until done]**.

**Slice 2: Settings layout, search, import, escape hatch.** Security review: yes for import (reads a credential).
Left section list, 960 x 720, search over all sections, Advanced section (open files, doctor), import from `{env:}`/`{file:}`/
`auth.json`, delete-with-provider. Acceptance: every section reachable by keyboard; import moves an env-backed provider to
`{secret:}` and leaves the variable; search finds any key by name.

**Slice 3: Models.** Security review: no. Default model, small model, aliases, profiles, maxTokens, fallback (<= 4), reprobe
minutes, price table, `authHeader` select, header values as saved secrets (this part: yes, short review). Acceptance: each writes
`synt.json` through `validate_versioned_config`; a new session picks them up; invalid input names the field.

**Slice 4: Permissions.** Security review: **yes**. Rule editor with `synthesis-permissions` validation, additional directories,
`autoMode` form; the 6 Guards RO rows become Confirm. Acceptance: an invalid rule is refused with the parser's message; an allow
rule needs the confirm; a managed deny cannot be removed or shadowed.

**As built (slice 4).** `desktop.md` section 6 "Permissions section". Differences: the tool "select" is a row of buttons that wrap
the typed pattern; the classifier model is a text box (no picker); deny and ask rules are added without a question and removed with
one; rules of other files are listed under each list. A hand-written rule the editor would refuse stays as it is and can be removed.

**Slice 5: MCP.** Security review: **yes**. Edit, enable, env/headers with saved secrets bound to the server, tool lists,
approvals by hash, env passthrough. Acceptance: a stdio server with a pasted token starts and the token is masked in its tool output;
changing the server command invalidates its saved values.

**As built (slice 5).** The writers are `synthesis_app::mcp_cfg` (user `synt.json` `mcpServers` only; entries of other shapes can be
turned off or removed, not edited), called by the desktop in process, so there is no new engine method and no MCP editor in WSL mode.
Bindings and limits: `SECURITY.md` "MCP servers from Settings". `enabled: false` is now honoured in a `mcpServers` entry.
`enableAllProjectMcpServers` stays read-only because the engine does not read it (4.4 asked for a switch). Not built: per-project
(`projects.<path>`) editing, live status from a running session, the per-server network / writable / sandbox settings.

**Slice 6: Hooks, verification checks, notify, worktree.** Security review: **yes** (commands). Acceptance: each command field
needs confirm, is written atomically, runs in the next session; project hooks shown read-only.

**Slice 7: Browser.** Security review: **yes**. Saved login secrets pasted and bound to their origins (existing `origins` field),
profiles, pre-approvals, unsandboxed switch with confirm. Acceptance: a saved login secret fills only its origins; screenshots
policy unchanged.

**Slice 8: The remaining keys.** Security review: short (peers `share_commands`, `accept_delegation`, `env`). Orchestrator 9,
conductor 5, peers form, `env` table, `claude.readUserConfig`. Acceptance: `schema.rs` test "every key the loaders accept has a
field" (a list taken from `ORCHESTRATOR_KEYS`, the conductor match, peers `from_settings`) passes; gap count of 2.5 is 0 except
items decided out of scope.

**As built (slices 6 to 8).** Per key: `desktop.md` section 6. Differences from the text above:
- Compound settings are written by `synthesis_settings_ui::Compound` (`question`, then `commit`), not by new engine methods.
- A hook is one entry (event, matcher, command, `if`, timeout, `fail_open`); a command of several lines can only be removed.
- `synt.notify` is one form saved whole; kind `desktop` is offered with a note that the app has no notifier.
- `synt.worktree.gitPath` and `synt.browser.path` are typed paths, not a file picker.
- Browser login values: `{secret:browser/<name>}` (new `Source::Saved`), bound to origins and field kind; values under 8
  characters cannot be saved (use `{env:}`). `synt.browser.allow_with_mcp`, which 2.1 missed, has a switch too.
- `synt.browser.path` (Q4): user file only; `SYNT_BROWSER_PATH` wins; a path inside the workspace is ignored at run time.
- `claude.readUserConfig` has no switch: nothing reads it (a note under Advanced).
- "Every key the loaders accept has a field": `crates/synthesis-settings-ui/tests/keys.rs`, reading the loaders' sources.

## 6. Operations

- **Logs / events**: `secret.saved|deleted|binding_mismatch|unreadable` notices with name and backend, never value; doctor lines
  as 3.9. Desktop status line per provider (dot + text) is the person's "alert".
- **Metrics**: none new (no telemetry in the product).
- **Runbook (docs/SECURITY.md + help text)**: "Synthesis can't read your saved key" -> causes (keychain reset, prompt dismissed,
  profile moved, GNOME/KDE switch, copied home) -> re-enter in Settings; "binding mismatch" -> the address changed, re-enter;
  "saved unencrypted" -> what it means, how to move to secure storage; how to delete everything: Settings > Advanced > "Delete all
  saved keys" (store entries + index + fallback files).
- **Rollback**: references are additive. Downgrading to a build without `{secret:}` leaves `{secret:...}` unresolved ("unknown
  reference") and the provider without a key; the person sets `{env:}` again. The store entries stay until deleted. No migration of
  existing files is ever automatic, so there is nothing to undo.

## 7. Threat model

| Threat | Defence |
|---|---|
| Prompt injection makes the agent read the key (`cat`, `security`, `secret-tool`) | OS store not a file; fallback and `keys/` in sandbox deny and file-tool secret policy (3.6); Bash ask rules; macOS Keychain ACL prompt for any other binary; redactor masks the exact value in all output before the model (3.3); `secret.reveal` not reachable by tools |
| Project or hand edit points `baseURL` at an attacker to exfiltrate a stored key | project config cannot set `baseURL`/`apiKey`/headers (`config.md` §9); `{secret:}` not resolved from project layer; binding to id + base URL + protocol (3.3 step 3); `SYNT_BASE_URL` override also fails the binding |
| Redirect from the gateway carries the key to another host | `Policy::none()` (`synthesis-providers/src/http.rs:80`) |
| A tool, hook, MCP server, peer or orchestrator worker writes or replaces a key (to point a session at its own gateway with its own key) | write methods only on the stdio owner channel; a planted `{secret:}` with a foreign binding is dropped; a planted key for an existing name requires same-user code execution, which is out of scope |
| macOS ad-hoc signature: re-prompts after every update; user trains themselves to click Allow for any binary | one reader binary; prompt text names Synthesis; Developer ID signing for releases (Q5); fallback design B if prompts are unbearable |
| Key in crash logs, traces, screenshots, clipboard history | 3.5 |
| Same-user malware | out of scope (no OS store protects on Windows/Linux; documented, as Electron does) |
| Backups or dotfile sync copy the fallback file | label "unencrypted", file under `secrets/` (0700), `synt doctor` warns about wide modes; OS store preferred |
| WSL engine: Windows Credential Manager not reachable from the distro | WSL mode uses the distro's store or the fallback file inside the distro; the UI says "saved inside WSL (<distro>)" |

## 8. Diagram

```
Settings (desktop, GPUI)                 bundled `synt engine --stdio` (only store reader/writer)
  masked field --Save--> secret.set ------> synthesis-secrets ---> OS store (Keychain / CredMan / Secret Service)
                         provider.save ---> synt.json {secret:NAME}      \--> consent --> ~/.synt/secrets/*.json (0600)
  eye icon -----------> secret.reveal (20 s, owner channel only)
Session / `synt run` / CLI:
  synt.json --substitute--> {secret:NAME} --read--> payload --binding(id, base_url, protocol)?--> Credential
       --> provider HTTP (no redirects)      --> Redactor (tool output, events, transcript, summarizer)
Sandboxed commands / file tools: ~/.synt/{secrets,secrets.json,keys} denied; `security`/`secret-tool`/`cmdkey` -> ask
```

## 9. Open questions (recommended default in bold)

1. Should the CLI get a writer (`synt auth set <provider>`, reading a TTY without echo)? **No for now**; the desktop is the
   writer, the CLI reads; revisit if headless users ask.
2. Popup size and navigation: **960 x 720 with a left section list** (today 720 x 640 with tabs, `desktop.md:501`)?
3. A saved key and `SYNT_API_KEY` both present for Anthropic: **keep the documented order (env wins) and show it on the card**.
4. `SYNT_BROWSER_PATH` as a setting `synt.browser.path` (user file only, file picker)? **Yes, in slice 8**.
5. Sign release builds with a Developer ID (macOS) and Authenticode (Windows) so Keychain "Always Allow" survives updates?
   **Yes for releases**; dev builds accept the prompts.

## 10. Follow-ups for the planner

- Escalate the ADR-011 amendment (3.10) to the owner for sign-off before slice 1 merges; then update `CLAUDE.md` (ADR-011 bullet:
  "no keychain, and Rust never writes credentials"), `docs/specs/config.md` §8, `docs/specs/desktop.md` §1 (line 20) and §6
  ("there is no field for an API key"), `docs/research/crates.md:25`, `docs/specs/README.md:33`,
  `docs/architecture/outcome-orchestration-gap-analysis.md:134`, `docs/architecture/outcome-orchestration-threat-model.md:18`.
- Probe before slice 1 (explorer/developer): Seatbelt `mach-lookup` deny for the Security server and its side effects; whether the
  bubblewrap profile exposes the D-Bus session bus; what `keyring-core`'s exact API and mock store are; how the Anthropic adapter
  builds the request path from `baseURL`; whether release builds are ad-hoc signed (`packaging/`).
- Real-machine checks (B8-style, cannot be done in CI): macOS prompts across desktop / bundled synt / PATH synt and over SSH;
  Windows Credential Manager size limit (2560-byte blob is the documented Win32 limit **[unverified for this crate]**) and ACL of the
  fallback folder; Linux GNOME, KDE, and a headless box; WSL.
- Consider adding `synt.json` itself to `synthesis_state_paths` (it may hold inline literal keys today); out of this spec's scope.
- Security review gates: slices 1, 2 (import), 4, 5, 6, 7; short review for 3 (header secrets) and 8.
