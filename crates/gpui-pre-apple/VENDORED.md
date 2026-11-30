# gpui-pre-apple 0.3.10, vendored with a small patch

- Source: crates.io `gpui-pre-apple` 0.3.10 (Apache-2.0, `LICENSE-APACHE` kept), `.crate` sha256
  `e97cd068d8134b4e073321b946491760aa1e4511e486084a92e73b9174bff78a` (the checksum `Cargo.lock` had for the registry
  crate). Everything is the unpacked crate byte for byte except Cargo's `.cargo-ok` and `.cargo_vcs_info.json`
  (not copied) and the patch below.
- Why: `add_fonts` hands bundled bytes to Core Text as one font, the default instance, so every weight of the
  app's variable Google Sans drew as Regular (owner decision 2026-11-30, `docs/specs/desktop.md` "Typography").
- Patch (`synthesis patch` marks it), `src/text_system.rs` only: for an embedded font with a "Weight" axis,
  `add_fonts` also adds its instances at 500, 600 and 700 (`weight_instances`,
  `CGFontCreateCopyWithVariations` through the safe `core-graphics` wrapper). Static fonts are untouched.
- Test: `bundled_google_sans_draws_each_weight` in `apps/desktop/src/brand.rs` (macOS).
- Wired in the root `Cargo.toml` by `[patch.crates-io] gpui-pre-apple = { path = "crates/gpui-pre-apple" }` and
  listed in the workspace `exclude`.
- On a gpui bump: copy the new crate over, re-apply the patch, run that test.
