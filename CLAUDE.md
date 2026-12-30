# ShinScan

ShinScan (`SCAN-LAB`) is a full-Rust native scanning app built on **pure upstream Rune** (`third_party/rune`).

- **Read [`docs/SPEC.md`](docs/SPEC.md) and [`docs/CONTROLS.md`](docs/CONTROLS.md) first.** They are the concise source of truth for current architecture, state invariants, and canonical control placement.
- [`docs/DESIGN.md`](docs/DESIGN.md) is the historical research & decision log (reference only; do not reintroduce superseded UI designs from it).
- `VueScan/`, `VueScan2/`: local reference installs only; never modify.
- `third_party/rune/`: upstream `anomalyco/rune` submodule (no custom fork patches). Check `third_party/rune/Cargo.toml` for any `[patch.crates-io]` overrides whenever pulling upstream Rune (none at `fbd2fa8c7`).
- `shinscan/`: the Cargo workspace. Build with `cargo build --release -j 6` (keep CPU below 100%); `dxcompiler.dll` sits beside the exe.
- **Preflight before handing over any build:** run `pwsh -File shinscan/tools/preflight.ps1` and inspect the stress screenshots in `$env:TEMP\ShinScan-preflight` (zoomed A4 Embed + red bounds across all 3 inspector styles, narrow-window before/after, release GUI subsystem check, paired filter do-no-harm tests, tilted receipt pipeline test).
- **Image filter test rule:** every filter or detector change must include *paired* unit tests—positive ("fixes the target artifact") AND do-no-harm ("preserves crisp text/edges and upright orientation").
- **Test documents are invented:** draw them with `shinscan/tools/test-documents.py`, never add a real scan. Every kind of document has one, checked by `shinscan/app/src/document_tests.rs`.
- **Single binary rule:** keep release builds on `#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]` and use `.lnk` shortcuts / `--layout=...` rather than duplicating `.exe` files (avoids Windows Terminal popups and repeated Firewall/Defender prompts).
- **Commits and PR titles** follow Conventional Commits (`type(scope): summary`). Put backticks around code identifiers in PR titles, as in ``fix(scan): hide the test scanner unless `SHINSCAN_DEMO` is set``. A squash merge makes the title the commit subject on `main`.
- `spikes/`: throw-away prototypes.
- Run side sessions strictly one at a time (no 100% CPU/GPU).
