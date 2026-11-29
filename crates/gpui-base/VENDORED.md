# gpui-base 0.8.1, vendored with a small patch

- Source: crates.io `gpui-base` 0.8.1 (Apache-2.0, `LICENSE-APACHE` kept), `.crate` sha256
  `d862bc8f2e27710039013d075ac4995892e9687ff207fa530f880cbcd513936f` (the checksum `Cargo.lock` had for the registry
  crate). Everything is the unpacked crate byte for byte except `Cargo.lock` (not copied) and the patch below.
- Why: gpui-base has no way to style `**bold**` text (`mark_highlight` sets only the bold weight). Owner decision
  2026-11-29 (replaces 2026-11-24, bold in the light accent): bold is Medium in the strong text colour.
- Patch (`// synthesis patch` / `(synthesis patch)` marks it), `src/text/style.rs` and `src/text/node.rs`:
  - `TextViewStyle` gets `strong: Option<Hsla>` (default `None`, part of `PartialEq`), `with_strong(color)` and `strong()`.
  - `mark_highlight`: `if mark.bold { ...; highlight.color = node_cx.style.strong(); }`. With `None` nothing changes;
    inline code, links and highlights still apply after it and win.
  - `TextViewStyle::with_strong_weight(weight)` / `strong_weight()` (default: bold): the weight of bold runs.
  - Header cells: `TextViewStyle::with_centered_table_head()` / `centers_table_head()` (default off); in
    `render_table_rows` the header row (row 0) uses `ColumnumnAlign::Center` instead of the column alignment. Body cells,
    selection and copy (`to_markdown`) keep the markdown alignment.
  - `CODE_FONT_RANGES` (`style.rs`, read in `CodeBlock::render`): a process-wide hook naming the ranges of a code
    block's text set in another family. The app sets it to keep indentation and drawings in Fira Code (the app font,
    Inter, is proportional; owner decision 2026-11-29).
- Used by: `assistant_style` in `apps/desktop/src/tui_view/chat.rs` (`.with_strong(TEXT_STRONG).with_strong_weight(MEDIUM)`), so the TUI chat,
  run blocks and Super Agent markdown get it.
- Wired in the root `Cargo.toml` by `[patch.crates-io] gpui-base = { path = "crates/gpui-base" }`; `exclude =
  ["vendor", "crates/gpui-base"]` keeps it out of the workspace (fmt, clippy, tests skip it).
- On a gpui-component / gpui-base bump: unpack the new `gpui-base` into this directory, re-apply the patch above
  (about 25 lines, `git log -p -- crates/gpui-base` shows it), update the version and sha256 here, or drop the patch
  and this directory if upstream gained a bold colour.
