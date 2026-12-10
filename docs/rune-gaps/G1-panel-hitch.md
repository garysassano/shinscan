# G1: Big-panel hitch and per-frame UI cost

Investigated 2026-12-10, rune @ `afd6ec0`.

**Verdict:** no fork change is needed. rune already has the tools: `memo` and `virtual_rows`. The spike just didn't use them. Most of the "~200 ms first frame" is our own compositor's GPU setup, not the panel. Fix it app-side, in the settings-panel generator (shared with G5).

## Method

- Prototype: `spikes/rune-g1/`, a copy of `spikes/rune-viewer`.
  - Built with rune `features = ["tooling", "frame-profile"]`, using its own `target/`.
  - `SCANLAB_G1=base|memo|virt|virtmemo` picks the variant. `SCANLAB_G1_OVERSCAN` sets the virtual-list overscan.
  - New bench mode `SCANLAB_BENCH_MODE=open`: the options panel is hidden for 30 frames, then shown for 30, and so on. Each switch to shown is a panel-open event.
  - The app has no state change otherwise, but `poll` still forces a commit each frame.
- Timers:
  - rune's per-phase timers (`rune::take_frame_phases()`): view, commit, layout, text, paint, apply.
  - Our own timer around `view()` and around `options_panel()`.
  - rune's `update_ms` and our compositor's render time.
  - Node counts come from `RUNE_FRAME_LOG`.
- Runs: `spikes/rune-g1/bench.sh VARIANT MODE 5`. It wraps a copy of `run_top.ps1` that also prints the `[g1]` lines, and keeps the window restored. 5 s per run, one run at a time, RTX 5080, 160 Hz.
- All variants use the same binary, so the frame-profile overhead is the same in every comparison.
- Caveats:
  - These are single 5 s runs. Cold first-frame numbers vary by about ±30% between runs.
  - Two early `virt` runs showed 250 ms frame gaps (80 frames in 5 s). A rerun with the frame log was clean (772 frames in 3 s, no loop or stall reasons logged). I treat those gaps as window occlusion during the harness run, not as a rune bug. Their numbers are marked * below.
- Phase meanings: "commit" includes rune's view, layout and text phases. "rune view" includes our app view, plus rune's `build_tree`.

## Profile breakdown

### First frame (warm disk, panel visible from the start)

| | ms |
|---|---|
| Our compositor's GPU setup: 358 MB texture upload queued (54 ms), then shader modules and pipelines | **160** |
| rune's `ui.prepare`/draw and the rest of the compositor render | ~27 |
| rune UI build, panel hidden: commit 10.1 + paint 4.7 + apply 1.6 | 16 |
| rune UI build, panel shown: commit 32.8 (app view 10.3, of which panel 8.7; layout 8.2; text 3.7) + paint 9.0 + apply 5.6 | **47** |

- **The panel adds ~31 ms to the first frame.** Most of that is one-time cold cost:
  - first shaping of ~630 glyphs, and their rasterisation (paint 9.0 vs 4.7);
  - the first run of the widget builders (app view 8.7 ms cold, against 0.5 ms warm).
- The ~200 ms headless number was mostly the image texture and pipeline setup. Pipeline compile time is G3's topic (DXC).

### Opening the 200-option panel after startup (base)

| | total | app view | rune view | commit | layout (Taffy) | text | paint | apply | render |
|---|---|---|---|---|---|---|---|---|---|
| First open (labels never shaped before) | **9.3** | 1.1 | 1.3 | 6.8 | 4.0 | 1.4 | 1.7 | 0.7 | 0.6 |
| Later opens, mean of 23 | **6.0** | 0.7 | 0.9 | 4.4 | 2.5 | 0.01 | 1.0 | 0.4 | 0.6 |

- A later open is one ~6 ms frame. The next three frames are normal (~2.5 ms each).
- That fits inside one 6.25 ms refresh at 160 Hz, so it shows at most as one dropped frame.
- The cost is about 0.025 ms per option row, for ~1,470 nodes: hidden 327 nodes → shown 1,798 nodes, 719 instances.

### Steady frames with the panel visible (base)

| | total | update | app view | rune view | commit | layout | paint | apply | render |
|---|---|---|---|---|---|---|---|---|---|
| Panel shown, no change | **2.41** | 1.80 | 0.58 | 0.71 | 1.50 | 0.03 | 0.26 | 0.37 | 0.61 |
| Panel shown, one option changes per frame (`ui` mode) | 2.43 | 1.81 | 0.56 | 0.68 | 1.50 | 0.07 | 0.26 | 0.36 | 0.62 |
| Panel hidden | 1.00 | 0.46 | 0.08 | 0.19 | 0.38 | 0.02 | 0.05 | 0.08 | 0.54 |

The panel costs **~1.4 ms on every commit**, split as:
- **~0.5 ms** in our view code (building 200 rows of rune-kit widgets);
- **~0.8 ms** in rune flattening and reconciling the rebuilt tree;
- ~0.2 ms paint and ~0.3 ms apply.

Taffy layout is almost free while nothing changes size (0.03 ms): rune keeps each node's measured size. Text shaping is also free once strings are known (0.01–0.02 ms).

## Root causes

1. **Every commit rebuilds and re-flattens the whole view.**
   - `RuntimeCore::measure` calls the app's `view` and `build_tree` on every commit (`third_party/rune/crates/rune/src/runtime/commit/measure.rs:475` onwards).
   - The `El` tree is then flattened into the retained node array: `flatten_with_buf`, `runtime/commit/flatten.rs:322`.
   - Paint walks all mounted nodes: `runtime/paint/build.rs:17`.
   - Apply reconciles the motion scene: `runtime/commit/apply.rs:22`.
   - This is by design: views are plain functions. The spike's `options_panel` (`spikes/rune-viewer/src/main.rs:162-174`) builds all 200 rows eagerly and uses no `memo`. The cost is ~1,500 nodes per commit.
2. **Panel open = laying out ~1,500 new nodes at once.**
   - Taffy layout of the new subtree takes 2.5 ms (`runtime/commit/relayout.rs:453`, `live_size.rs:392`).
   - Flatten takes ~1 ms and paint ~1 ms.
   - Nothing here is pathological. It is linear in mounted nodes.
3. **First-frame cold costs:**
   - **Ours:** image texture upload and pipeline creation inside `Compositor::render` on frame 1 (`spikes/rune-viewer/src/main.rs:470-473`): 160 ms.
   - **rune's:** first-time text shaping, glyph rasterisation and atlas upload, plus first-run widget code: ~31 ms extra with the panel.
4. **Not a cause:**
   - Text shaping is already cached across frames. A new text-shaping cache would gain ~0 on steady frames, and at most ~1.4 ms on the first open.
   - Collapsed groups are already lazily built: the view adds no rows for a closed group, and that costs nothing.

## Fix options

The first five rows were measured: open mode, mean of later opens. Nodes are the panel-shown maximum.

| Option | Where | Steady, panel shown | Panel open | First open | Nodes | Notes |
|---|---|---|---|---|---|---|
| base (as spike 2) | | 2.41 ms | 6.0 ms | 9.3 ms | 1,798 | |
| **`memo` per row** (`rune::memo`, `crates/rune/src/memo.rs:649`), version = per-option revision | app | **1.46 ms (−40%)**; `ui` mode 1.54 | 6.5 | 9.7 | 1,798 | Helps every rebuild. Can't help the first build, and memos are dropped while the panel is hidden. |
| `virtual_rows` per group, default overscan 2 (`crates/rune/src/el/virtual_rows.rs:105`) | app | 2.9* / 2.8* | 6.8–10.6* | 6.8 | ~1,800 | At 200 rows the list is only ~4 viewports long, so ±2 viewports mounts nearly everything. No gain. |
| `virtual_rows` + `memo`, overscan 2 | app | 1.68 (`ui` 1.65) | 6.5 | 7.1 | | Same as memo alone. |
| **`virtual_rows` + `memo`, overscan 0.25** | app | **1.34 ms (−45%)** | **4.2 ms (−30%)** | 7.4 | 1,214 | Best measured. Trade-offs: offscreen rows have no elements (a11y, Tab order and find see only built rows), and row heights are estimated before first mount. |
| Smaller panels: tabs or groups that start collapsed, as VueScan's ~30–40 options per tab | app | est. ~1.1–1.2 ms (0.03 ms/row unmemoised, ~0 with memo) | est. ~1.5–2 ms per tab | est. ~2.5 ms | ~300 per tab | Estimated from the measured ~0.025 ms per row; not run. Free in rune: closed groups build nothing. |
| Text-shaping cache | fork | ~0 | ~0 | −1.4 ms at most | | Already cached. Not worth it. |
| Deeper subtree caching (skip flatten/paint for reused `memo` subtrees; rune has a `memo::retained` region module that may already do part of this) | fork | could reach ~1.0–1.1 ms, the panel-hidden floor; memo leaves ~0.45 ms of panel cost | 0 | 0 | | Only worth it if that ~0.45 ms ever matters. Frame rate isn't a goal, so not now. |
| Defer startup work: upload the image and build pipelines off frame 1 (background thread, or after the first frame) | app | | | | | First frame −160 ms. Pipeline-compile part overlaps G3. |

## Prototype results (before → after)

`spikes/rune-g1`, base → `virtmemo` with overscan 0.25. Use memo alone if virtualisation's trade-offs aren't wanted.

| | before (base) | after (virtmemo, 0.25) | after (memo only) |
|---|---|---|---|
| Steady frame, panel shown (update + render) | 2.41 ms (p95 2.65) | **1.34 ms** (p95 1.51) | 1.46 ms (p95 1.67) |
| Steady frame, one option changing per frame | 2.43 ms | 1.65 ms (overscan 2) | 1.54 ms |
| Panel-open frame (later opens) | 6.0 ms | **4.2 ms** | 6.5 ms |
| First panel open (cold text) | 9.3 ms | 7.4 ms | 9.7 ms |
| First app frame: rune UI build with panel | ~47 ms (phases) | ~42 ms (`ui` mode, overscan 2) | ~33 ms (`ui` mode) |
| First app frame: compositor render, of which our GPU setup | 187 / 160 ms | same | same |

First-frame build numbers are single cold runs and noisy. The memo-only run's lower figure is more likely run-to-run variance than a real gain.

## Recommendation

**Work around it in the app; change nothing in the fork for G1.**

1. Build the settings panel (the G5 generator) on these rules:
   - **Page or tab the options** (VueScan-like tabs, ~30–40 options each). Groups start collapsed where that makes sense.
   - **Wrap every option row in `memo`.** Use the option key as its id, and a per-option revision counter as its version, bumped by every handler and by programmatic changes.
   - **Selects:** call `Select::build_trigger` inside the memo, and `Select::build_overlay` at the root for the one open select (`crates/rune-kit/src/overlays/select.rs:479,593`).
   - Use **`virtual_rows` with a small overscan (~0.25–0.5)** only for lists longer than a few viewports, such as a search-all-options view or a scan queue.

   Expected result: panel opens ~1.5–2 ms (no visible hitch), and steady panel cost ≈ 0.1–0.2 ms per frame.
2. **Move the image upload and pipeline creation off the first frame.** That is the real "200 ms" (160 ms of it). Coordinate with G3 on pipeline caching and DXC.
3. **Fork follow-up:** later, and only if needed, try making reused `memo` subtrees skip flatten/paint (see the `memo::retained` module). That removes the remaining ~0.45 ms per commit. Not needed while frame rate isn't a goal.
