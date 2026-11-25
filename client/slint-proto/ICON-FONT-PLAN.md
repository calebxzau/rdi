# Icon font subset at build time

Approved by the owner 2026-11-25. **Start only after J6a is committed**: `build.rs`, `Cargo.toml`
and `Cargo.lock` hold uncommitted J6a changes, and this work gets its own commit on top.

## Why

The ship exe embeds the whole `assets/fonts/symbolsnerdfont.ttf` (2.4MB, 10410 glyphs) through
`import "../assets/fonts/symbolsnerdfont.ttf";` in `ui/app.slint`, but the launcher uses 86 icons.
A fontTools trial subset of those 86 is 18KB. See the size breakdown in the 2026-11-25 measurement
(exe 56.4MB; fonts 7.2MB of it).

## Facts checked

- All icon code points are `\u{...}` escapes in `ui/**/*.slint` and `src/**/*.rs`; no literal
  private-use characters, no code points built at run time, none from master or common.
- The font is used by family name: `Theme.symbols = "Symbols Nerd Font"` (`ui/theme.slint`), so the
  subset must keep the name table's family name.
- Slint has no public run-time font registration; fonts come from `.slint` imports, which resolve
  through the include path (`i-slint-compiler` `find_file_in_include_path`). Live preview passes
  the include paths on (`generator/rust_live_preview.rs:189`), so `cargo preview-run` keeps working.
- Library: Google's klippa was renamed **skera** (fontations, 2026-02); `skera 0.10.0` on crates.io,
  MIT OR Apache-2.0. The crates.io crate named `klippa` is an unrelated geometry crate. typst's
  `subsetter` is PDF-only (drops tables needed for rendering). skera pulls read-fonts 0.47 /
  write-fonts 0.56 / skrifa 0.50 (Slint uses 0.41 / 0.50 / 0.44): build-only, not in the exe.

## Decisions

- D1 skera `=0.10.0`, pinned; upgrade deliberately (0.x, frequent breaking releases).
- D2 The Slint LSP cannot see `OUT_DIR`, so the editor flags `import "symbols-icons.ttf"` as
  missing. Accepted by the owner; compile and preview-run are unaffected.
- D3 Compose (`client/ui/assets/fonts`) is unchanged.
- D4 Subset only with the `release-layout` feature (owner, 2026-11-25), for dev compile speed.
  Measured with the subset in every build: a Rust edit reran `build.rs` (6.0s, nearly all the
  Slint compile), a dev incremental build went from about 39s to 45s. Other builds, including
  `cargo preview-run` (a release-profile build), copy the whole font and watch only the font file.
  Missing icons fail the release pack build; in dev they show as missing glyphs, as before.

## Steps

1. `crates/rdi-icon-font` (workspace member, build-dependency of the launcher):
   - deps `skera = "=0.10.0"`, `read-fonts = { version = "=0.47.0", default-features = false,
     features = ["std"] }`.
   - `collect_codepoints(roots)`: walk `*.slint` and `*.rs`; collect `\u{HEX}` escapes and literal
     characters in U+E000–U+F8FF and U+F0000–U+10FFFF, with file:line for each use.
   - `subset(font, codepoints) -> Result<Vec<u8>, _>`: fail on code points missing from the source
     font, listing where each is used; skera `Plan::new` with empty gids, the code points,
     `DEFAULT_DROP_TABLES`, all scripts, `DEFAULT_LAYOUT_FEATURES`, name IDs 0–6, language 0x409;
     check the output with read-fonts (same family name, every code point maps to a glyph).
   - Tests: escapes and literals found, non-PUA escapes such as `\u{feff}` ignored; subset of the
     real `assets/fonts/symbolsnerdfont.ttf` keeps the family name and mappings; missing code point
     gives an error. `cargo test --workspace` in CI picks them up.
2. Launcher `build.rs`: write `OUT_DIR/symbols-icons.ttf` (subset with `release-layout`, else a
   copy of the whole font); `rerun-if-changed` for the source font, plus `ui` and `src` with
   `release-layout`; `slint_build::compile_with_config` with `with_include_paths(vec![OUT_DIR])`.
   `ui/app.slint` line 2 becomes `import "symbols-icons.ttf";`. The source font stays in `assets/`.
3. Validate: `cargo test -p rdi-icon-font`, `cargo test --workspace` (redirect inside pwsh, the pipe
   hangs otherwise); ship build size (expect about -2.4MB); a dev build after a `src` edit must not
   rerun `build.rs` (D4); `cargo-zigbuild check`
   for Linux and mac; `cargo preview-run` + slint MCP on screens with icons (title bar, tab bar,
   account menu, rooms) to confirm no missing glyphs.
4. Stop for the owner's check; commit only after acceptance.

## Result (2026-11-25)

Implemented with D4. `cargo test --workspace` green (launcher 463, renderer 66, rdi-release 7,
rdi-icon-font 6); clippy clean for the new crate and the launcher in both feature modes;
`cargo-zigbuild check` passes for x86_64 Linux and aarch64 macOS. Ship exe 56,423,424 →
53,998,592 bytes (zstd -19: 20.4MB → 19.1MB); the subset font is 17,912 bytes. A dev build after a
`src` edit compiles only the binary (39.5s, no `build.rs` run). The ship exe, started in a fresh
folder, shows every title bar and login icon and exits 0 on close. Owner asked to commit.
