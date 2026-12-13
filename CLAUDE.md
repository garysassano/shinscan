# ShinScan

ShinScan (`SCAN-LAB`) is a full-Rust native scanning app built on **pure upstream Rune** (`third_party/rune`).

- **Read [`docs/SPEC.md`](docs/SPEC.md) and [`docs/CONTROLS.md`](docs/CONTROLS.md) first.** They are the concise source of truth for current architecture, state invariants, and canonical control placement.
- [`docs/DESIGN.md`](docs/DESIGN.md) is the historical research & decision log (reference only; do not reintroduce superseded UI designs from it).
- `VueScan/`, `VueScan2/`: local reference installs only; never modify.
- `third_party/rune/`: upstream `anomalyco/rune` checkout (no custom fork patches). Keep `[patch.crates-io]` in `shinscan/Cargo.toml` synced with `third_party/rune/Cargo.toml` whenever pulling upstream Rune.
- `shinscan/`: the Cargo workspace. Build with `cargo build --release -j 6` (keep CPU below 100%); `dxcompiler.dll` sits beside the exe.
- `spikes/`: throw-away prototypes.
- Run side sessions strictly one at a time (no 100% CPU/GPU).
