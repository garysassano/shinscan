# G2: Executable size

**Status:** investigated, 2026-12-10. **Verdict:** fix on the app side (release profile plus one feature). Nothing to change in the fork.

**Result:** the spike exe goes from **42.83 MB to 29.53 MB (−31%)** with identical rendering and every UI/UX feature kept. With the `--snap` tooling kept in, the exe is 30.82 MB.

## Setup
- App: `spikes/rune-viewer` (rune `third_party/rune` @ afd6ec0, with rune-kit), rustc 1.100.1, x86_64-pc-windows-msvc.
- Built from a copy in the scratchpad with absolute paths, so no shared manifest was edited. Own `CARGO_TARGET_DIR`, `cargo build -j 6`, one build at a time.
- Profile variants were set through `CARGO_PROFILE_RELEASE_*` environment variables.
- The baseline rebuild reproduced the spike's exe byte for byte in size: 42,828,288 B.

## Size breakdown (baseline, 42,828,288 B)

PE sections:

| Section | Bytes | Contents |
|---|---|---|
| `.text` | 31,946,752 (74.6%) | machine code |
| `.rdata` | 9,725,952 (22.7%) | constants and embedded data: Inter fonts (~1.25 MB), ICU4X data, DXBC shaders, cursor PNGs… |
| `.pdata` | 1,041,920 | unwind tables (scale with code size) |
| `.reloc` + `.data` | 112,640 | |

`.text` by crate (`cargo bloat --release --crates`; cargo-bloat calls its own numbers approximate):

| Crate | Code | Share of `.text` |
|---|---|---|
| **rune** | **13.3 MiB** | **43.7%** |
| std | 2.7 MiB | 9.0% |
| rune_text | 2.5 MiB | 8.3% |
| naga | 1.3 MiB | 4.3% |
| wgpu_core | 1.2 MiB | 4.1% |
| rune_kit | 736 KiB | 2.4% |
| skrifa, rune_image, wgpu_hal, rune_edit, harfrust, rune_transfer, read_fonts, usvg, image | 300–520 KiB each | ~12% together |
| moxcms, rune_present, accesskit_windows, rune_motion, rune_core, image_webp, rune_media, tiny_skia, winit, taffy, rune_headless… | <280 KiB each | |
| scan_core (our code) | 135 KiB | 0.4% |
| 116 more crates | 950 KiB | 3.0% |

How rune's 13.3 MiB is spread (`cargo bloat --filter rune`):
- **It's a long tail, not a few big items:** ~9,650 functions. The largest is `RuntimeCore::build` at 254 KiB; nothing else tops 130 KiB.
- **Code tied to `tooling` shows up in the top 25:** `playground::live::LiveCore::sidebar`/`open_view`, `tooling::trace::Trace`, `tooling::headless::…HostedWindow`, `InspectBridge`, `tooling::virtual_desktop::run`.

## Root cause

**Feature unification is not the cause (hypothesis refuted).**
- Only the viewer turns on rune's default features: `cargo tree -e features -i rune`.
- rune-kit takes `rune = { workspace = true }` (`third_party/rune/crates/rune-kit/Cargo.toml:11`), and rune's workspace sets `default-features = false` (`third_party/rune/Cargo.toml:229`). rune-headless and the other rune crates do the same.

**Most of rune's default features compile to nothing on Windows anyway** (`crates/rune/Cargo.toml:10-148`):
- `audio-decode`, `dbus`, `hunspell`, `jspi`, `macos-media`, `ogg-audio`, `web-video`, `wayland-*` and `x11` are cfg-gated to other platforms. Native targets always link the raster codecs.
- The defaults that *do* matter on Windows are user-visible:
  - `accessibility` is AccessKit, which screen readers use. With defaults off, the `accesskit_windows` patch goes unused in the crate graph.
  - `embedded-fonts` is the Inter fallback font (`rune-text/src/fonts/default_fonts.rs:5-10`). The viewer registers no fonts of its own, so without it the text falls back to system fonts.

  So **`default-features = false` must not be used.** It saves little and silently costs accessibility and the look of the text. The earlier 5 KB result is hard to square with those two features (~1.25 MB of fonts plus ~0.4 MB of AccessKit). I didn't re-measure it, because the option is off the table either way.

**The real causes:**
1. **rune is large by design.** `crates/rune/src` has 2,589 source files (53 MB of source) covering windows, overlays, tray, menus, IME, drag and drop, motion, a11y and more. Only part of it is feature-gated. This accounts for 13.3 MiB of code, and rune_text, rune_kit and the other rune crates add ~5 MiB more. egui, iced and gpui are smaller because they do less.
2. **The spike uses a plain release profile** (`spikes/rune-viewer/Cargo.toml:16-17`: `[profile.release] debug = 1`, so opt-level 3, 16 codegen units, no cross-crate LTO). Spike workspaces don't inherit rune's own profile, which is likewise `codegen-units = 16` with no LTO (`third_party/rune/Cargo.toml:323-325`). With no LTO, a lot of duplicated generic code survives.
3. **The `tooling` feature is on in release** (`spikes/rune-viewer/Cargo.toml:11`, `features = ["tooling"]`). It links `--snap`, `--tree`, `--script`, the playground and the inspector: dev-only flags (`crates/rune/Cargo.toml:23-31`).

Not a cause:
- rune-kit's default `syntax` feature (the highlighter for 80 languages). The linker already discards it when nothing renders code, so `default-features = false` on rune-kit changed the size by +1 KB.
- `debug = 1`. On MSVC, debug info goes to the PDB, not the exe.

## Measurements

Each row adds to the one above.

| Variant | Exe bytes | Δ vs row above | Δ vs baseline |
|---|---|---|---|
| Baseline: spike as is (rune defaults + `tooling`, rune-kit defaults, release + `debug = 1`) | 42,828,288 | | |
| − `tooling` | 40,581,120 | −2,247,168 | −5.2% |
| − rune-kit `syntax` (`default-features = false`) | 40,582,144 | +1,024 | −5.2% |
| + `lto = "fat"`, `codegen-units = 1`, `debug = 0`, `strip = true` | 36,316,672 | −4,264,448 | −15.2% |
| **+ `opt-level = "s"`** | **29,534,208** | −6,782,464 | **−31.0%** |
| Same profile **with** `tooling` (dev/agent build that can `--snap`) | 30,818,304 | (`tooling` = 1.28 MB at this profile) | −28.0% |

Build time with `-j 6`: about 2.5 min for the spike profile, against 6.6 min (fat LTO, O3) and 5.1 min (fat LTO, `s`) for a clean build.

Not measured, by choice:
- **`panic = "abort"`.** It would remove rune's opt-in panic recovery (`App::recover_panics`, `crates/rune/src/runtime/panic_recovery.rs`), which shows a fallback UI instead of crashing. It also changes behaviour at rune's `catch_unwind` FFI boundaries (wndproc and others). That is a user-visible robustness loss, so it stays out.
- `opt-level = "z"`.
- Per-crate opt-levels.

## Check that the slim build renders the same
The check used the same scene in both builds: `SCANLAB_SIZE=2400x1600 rune-viewer --snap out.png --size 1240x760 --settle`, with DXC next to the exe.
- **Baseline exe:** two runs gave byte-identical PNGs, so the snapshot is deterministic.
- **Slim exe** (fat LTO + `opt-level = "s"` + `tooling`): two runs were also byte-identical to each other.
- **Baseline against slim:** 750 pixels differ out of 3.77 M. All of them lie in one 66×15 px box: the live memory readout, which says "151 MB" in the baseline and "149 MB" in the slim build. That is a measured value, not rendering. **Every other pixel is identical**, including text, widgets, image and histogram.
- **First-frame CPU,** from the snap's own report:
  - baseline: 154.0 ms, and 267 ms on an earlier run;
  - slim: 153.5 ms on a warm run, and 411 ms on the first run straight after the build.

  These are single cold/warm samples, not a benchmark. Frame-rate benchmarks were not run, as the task asked.

## Recipe (app side)
```toml
[dependencies]
# Keep rune's default features: accessibility (AccessKit) and the embedded Inter font are user-visible.
rune = { path = "…/crates/rune" }
rune-kit = { path = "…/crates/rune-kit" }   # default `syntax` costs nothing when unused

[features]
# Agent/dev flags (--snap, --tree, --script, playground). Debug builds always have them.
dev-tools = ["rune/tooling"]

# Shipping build: `cargo build --profile dist`. Leaves `release` (and benchmarks) unchanged.
[profile.dist]
inherits = "release"
lto = "fat"
codegen-units = 1
opt-level = "s"
debug = 0
strip = true
```
- `cargo build --profile dist` gives **29.5 MB**.
- `cargo build --profile dist --features dev-tools` gives 30.8 MB with `--snap`.
- The everyday `release` profile keeps fast incremental builds.

## What was given up
- **Nothing user-visible.**
  - Kept: all animations and widgets, accessibility, the embedded Inter font, every image codec, and panic recovery.
  - Rendering is pixel-identical apart from the live memory value.
- **Dev-only:** `--snap`/`--tree`/`--script` and the playground in the shipping build. They come back with `--features dev-tools` or in any debug build.
- **Developer cost:** a clean `dist` build takes ~5 min instead of ~2.5. That's why the recipe uses a separate profile.
- **Open risk:** `opt-level = "s"` can cost some CPU per frame.
  - The first-frame CPU didn't change measurably.
  - Not checked: per-frame UI cost and the big-panel hitch, which are G1's metrics. Before adopting `s` for good, compare one G1 hitch measurement between `dist` and `release`.
  - If it regresses, use `opt-level = 3` in `dist`, which gives **36.3 MB (−15%)**.

## Recommendation
- **App side: adopt the `dist` profile and the `dev-tools` feature above.**
- **Fork: no change needed.** What remains (29.5 MB, about 2× egui) is mostly rune's own breadth. Shrinking it further would mean feature-gating rune subsystems the app doesn't use: tray, spotlight, playground pieces still linked without `tooling`, overlays and so on. That is fork work with a small payoff and some ongoing maintenance cost. The user ranks size below UI/UX, so **ignore** it unless size becomes a requirement.
- **Never** use `default-features = false` on rune or `panic = "abort"` to save size.
