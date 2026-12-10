# ShinScan

ShinScan (working folder `SCAN-LAB`) is a full-Rust scanning app replacing VueScan, built on a fork of the rune UI framework.

**Read `docs/DESIGN.md` first.** It is the single source of truth for goals, research findings, the device-layer design, the UI framework decision, spikes and the decision log. Update it (including §11 Decision log) whenever something is decided, learned or changed.

- `VueScan/`, `VueScan2/`: reference installs only; never modify.
- `third_party/rune/`: rune clone (our fork base). Apps building rune must copy its `[patch.crates-io]` block.
- `shinscan/`: **the real app** (Cargo workspace, DESIGN §7). Build with `cargo build --release -j 6` (keep CPU below 100%); `dxcompiler.dll` must sit beside the exe.
- `spikes/`: throw-away prototypes.
- Run side sessions strictly one at a time (limited usage; no 100% CPU/GPU).
