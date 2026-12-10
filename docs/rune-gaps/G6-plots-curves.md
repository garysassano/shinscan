# G6: Interactive plots and curve editor

**Verdict:** the gap is real for *components*, not for *primitives*. rune-kit's `LineChart`/`BarChart` are display charts with band hover and nothing else: no pan, zoom, markers or draggable points. But rune already has every primitive the two scanner components need: element-local drag with phases, click counts, modifiers and Escape-cancel; pointer-move in local coordinates; a vector `Shape` canvas sized from layout, with exact cubic paths; a shape that rebuilds without a view rebuild (`canvas_with_live`); focus and keys; and, through G4's helper, GPU effect slots that other elements can layer over. Both components were built **app-side** (`spikes/rune-curves-g6/`: 778 lines of Rust for the two components and the spline, 82 of WGSL, 246 for the demo app), with no fork change. **Recommendation: an app-side crate (`scan-widgets`), not a fork component.**

## 1. What rune has today

### rune-kit charts (`crates/rune-kit/src/chart/`, 955 lines + 526 test lines)
| Feature | `LineChart` / `BarChart` |
|---|---|
| Data model | Categorical: equal-width x *bands* with labels, one value per band per series. No numeric x axis. |
| Drawing | Two `canvas(Shape)` layers in a fixed 100×100 `view_box` stretched to the plot (`chart/mod.rs:408-414`). Stroke widths and dots scale with the stretch. |
| Axes | y ticks from a "nice" scale (`Scale`, `chart/mod.rs:66`); x labels thinned to fit the width. No log scale. |
| Hover | Per band: each band is an element with `on_hover`; the app stores the index and passes it back with `.hovered(i)`, and the chart draws a guide line and a readout (`chart/mod.rs:27-43`, `line.rs`). Not continuous: no pointer position, no crosshair between bands. |
| Pan / zoom | None. |
| Markers, threshold lines, regions | None. |
| Draggable points | None. No `on_drag` anywhere in `chart/`. |
| Custom drawing | None: the marks are built inside; there is no hook to add your own shapes. |
| Accessibility | Good: bands are a `list` of `listitem`s with labels. |

So: fine for a dashboard sparkline, unusable for a histogram with levels or a curve editor.

### Other plot-like code in rune
- **`rune-kit::zoom_pan` (`ZoomPan`, `Canvas`)**: pan/zoom any content: drag pans, Ctrl+wheel or pinch zooms about the pointer, double-click fits, keys `+ - 0`; `to_content`/`to_viewport` map pointer coordinates (`zoom_pan/mod.rs`). This is the pan/zoom half of `egui_plot`, done generically. Not needed for 0–255 tone plots, useful if we ever zoom into a histogram.
- **`rune-kit::timeline`, `node_graph`**: examples of draggable items on a canvas with a state machine and transactions. More machinery than a curve editor needs.
- **Primitives used by the spike** (all public, `crates/rune/src`):
  - `El::on_drag` → `Drag { phase, x, y, w, h, dx, dy, clicks, … }` in the element's own points, plus `press_mods()` (Shift for fine drags) and `cancelled()` / `escaped()` (Escape restores) (`el/handlers.rs:130, 359-530`).
  - `El::on_pointer_move_local` → `PointerEvent { x, y, w, h }` local; `on_hover_change` for leave (`el/layout/pointer.rs:178-245`).
  - `canvas_with(|[w, h], scale| Shape)`: a shape built at the laid-out size, so dots stay round and lines 1 pt at any size (`el.rs:589`).
  - `canvas_with_live(&LiveRev, …)`: the shape rebuilds when `rev.bump()` is called, **without running the view or layout** (`el.rs:607`). The low-latency path for dragging curve points on a busy screen.
  - `Shape`: lines, polygons, `Path` with `cubic_to`, fills, strokes, `rounded_rect` (`rune-core/src/shape.rs`).
  - `El::on_key` + `focusable(true)`, `Key`/`Mods` (`el/focus.rs:165`).
  - `memo(id, version, build)` (`memo.rs:649`, G1).
  - `Cursor::{Grab, Grabbing, ResizeEw, …}`.

## 2. `egui_plot` 0.39 for comparison (read from its source, 8,876 lines)
| Feature | egui_plot 0.39 | rune today | Our components |
|---|---|---|---|
| Pan (drag), zoom (wheel/Ctrl, per axis), box zoom, double-click reset | yes (`allow_drag/zoom/scroll/boxed_zoom/double_click_reset`) | generic `ZoomPan` only | not needed for fixed 0–1 plots; `ZoomPan` if wanted |
| Hover readout with crosshair, custom `label_formatter` | yes | per band only | yes: continuous crosshair + In→Out readout |
| Items | Line, Points, Polygon, FilledArea, BarChart, BoxPlot, Arrows, Text, PlotImage, HLine/VLine, Span, Heatmap | line, bar | what we need, drawn directly |
| Legend, linked axes/cursors, axis formatters | yes | no | not needed |
| Log axis | no (log-10 *grid spacing* only; transform the data yourself) | no | log/linear in the shader |
| **Draggable points** | **no built-in**: the app reads `pointer_coordinate_drag_delta()` and moves its own data (egui demo "interaction") | no | yes, first-class (add, drag, tear-off/double-click delete, keys, undo) |
| GPU-drawn data | no (CPU tessellation; `PlotImage` for textures) | — | yes: bars straight from the GPU bins buffer |

`egui_plot` is a general-purpose plotting widget; neither of our components is a general plot. A histogram with levels and a curve editor are fixed-domain (0–1 by 0–1) editors whose value is in the interaction, which `egui_plot` leaves to the app anyway. **Porting `egui_plot` would buy pan/zoom/legends we don't need and still leave the editing to us.**

## 3. Component designs

### 3.1 Interactive histogram (`Histogram`)
```rust
// GPU side (G4 helper): one bins buffer, one program, one uniform per drawing slot.
let host = GpuHost::new(|b| HistRes::new(b, 2, &bins))
    .widget(HIST_SLOT, HistWidget { index: 0, backdrop: false, read: |s| (s.hist_view, s.levels) })
    .widget(CURVE_BG_SLOT, HistWidget { index: 1, backdrop: true, read: curve_bg_view });

// View: bars = GPU slot or its placeholder (G3); markers = rune shape above it.
let bars = gw::slot(s.gpu_ready, HIST_SLOT, "hist-bars", || placeholder("Preparing histogram…"));
memo("levels", (s.gpu_ready, lv.black.to_bits(), lv.white.to_bits(), lv.gamma.to_bits()), || {
    Histogram::new("levels", |s: &mut State| (&mut s.levels, &mut s.levels_edit))
        .height(130.0)
        .on_commit(|s, before: Levels| s.push(Undo::Levels(before)))
        .build(k, lv, bars)
})
```
- **Data:** `array<u32, 1024>` storage buffer = R, G, B, luminance × 256 bins, written by the existing compute pass (`scan_core::hist_wgsl`, extended with the luminance channel). The plot reads it in place: **no CPU readback, ever.**
- **Drawing:** a fragment shader (`spikes/rune-curves-g6/src/hist.wgsl`) through `rune_gpu_widget::Draw::quad`. Uniform: size, encoded flag, log/linear, black/white, channel (RGB overlay, R, G, B, luma), backdrop mode. Log scale is `log2(1+v)/log2(1+top)`, so empty bins stay at 0. The y scale ignores the two end bins so a clipped spike doesn't flatten the rest (as `hist_draw.wgsl` already did).
- **Clipping indicators:** the shader sums bins ≤ black and ≥ white and lights a corner triangle (blue shadows, red highlights) above 0.2 % of pixels. Inputs outside black…white are dimmed. A numeric "0.4 % clipped" would need those two sums on the CPU: one 16-byte async `map_async` per histogram rebuild, never per frame.
- **Markers:** black, grey (gamma) and white triangles in a 16 pt strip under the plot, plus lines through the plot: a `canvas_with` shape layered **above** the effect slot in painter order, theme-coloured, crisp at any scale. Grey marker = the input that maps to 0.5: `black + (white − black)·0.5^gamma`. Dragging it sets `gamma = ln t / ln 0.5`. Moving black or white keeps the grey marker's relative position (as Photoshop's Levels).
- **Interaction:** one `on_drag` on the widget: press picks the nearest marker within 10 pt, move sets it (black < white − 0.02), Escape restores, release calls `on_commit(before)` once if anything changed. Cursor `ResizeEw`.
- **Startup (G3):** `gw::slot` shows a placeholder until the GPU resources exist, then the slot fades in. The markers are CPU-drawn and work from frame 1.
- **For the app:** move the per-fragment sums (top, total, clip counts) into the compute pass as a small header in the same buffer; the spike recomputes them per fragment (fine for a 400×130 plot, wasteful in principle).

### 3.2 Tone-curve editor (`CurveEditor`)
```rust
CurveEditor::new("curve", |s: &mut State| { let ch = s.channel; (&mut s.curves[ch], &mut s.edit) })
    .side(408.0)
    .color(channel_color(ch))
    .ghost(&s.curves[other], other_color)            // other channels, faint
    .backdrop(gw::slot(ready, CURVE_BG_SLOT, …))     // the same GPU bins, faint, underneath
    .on_commit(|s, before: Curve| s.push(Undo::Curve(s.channel, before)))
    .build(k, &s.curves[ch], &s.edit)
```
- **Model:** `Curve { pts: Vec<[f32; 2]> }`, sorted by x, values 0–1, first and last point movable but never deleted; `insert` refuses x closer than 0.01 to a neighbour; `set` keeps x between neighbours. App state holds `[Curve; 4]` (master, R, G, B) plus a `CurveEdit` (selection, hover, the in-flight grab) per editor.
- **Spline:** monotone cubic Hermite, Fritsch–Carlson (`src/spline.rs`, 5 unit tests). Chosen over Photoshop's natural cubic and Catmull-Rom because it **never overshoots**: between two points the curve stays inside their y range, so curves never clip to 0/1 between points and S-curves stay well-behaved with close points. Exports `lut(n)` for the shader (256 or 1024 entries, uploaded per edit as a uniform/storage array) and `beziers()`: each Hermite segment is converted exactly to a cubic Bézier, so the drawn curve is the evaluated curve, with no sampling.
- **Composition:** output = master(channel(x)) for each of R, G, B. One LUT texture 1024×3 (or 4 rows), applied in `view.wgsl` after levels.
- **Interaction:**
  - press on a point (within 9 pt) grabs it; press elsewhere **adds** one and drags it in the same gesture. Within 12 pt of the curve the new point lands *on* the curve, so adding a point never changes the shape until you drag;
  - Shift = quarter-speed fine drag;
  - delete: double-click a point, drag an inner point > 28 pt off the plot (shown as a hollow ring and the curve redrawn without it before release, as in Lightroom), or Delete/Backspace;
  - keys when focused: arrows nudge the selected point by 1/255 (Shift: 10/255), `[` `]` select previous/next point;
  - Escape during a drag restores the curve;
  - hover: continuous crosshair with a dot on the curve and an "In 64 → Out 70" readout; otherwise the readout shows the selected point ("Point 4 of 5 · In 191 · Out 214"). Cursor `Grab` over a point.
- **Undo:** the editor keeps no history. Each finished gesture (or key) calls `on_commit(state, before)` **once**, so a drag of 200 mouse moves is one undo step. The app keeps one stack for all edits (`Undo::Curve(channel, curve) | Undo::Levels(levels)`), with undo and redo sharing one swap path. Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y through `AppSpec::on_key` (window-level; not yet verified, see §4).
- **Drawing:** one `canvas_with` shape: quarter grid, identity diagonal, ghost curves, the curve (2 pt, channel colour), points (filled when selected), hover crosshair. The GPU histogram of the channel being edited (luminance for master) is an effect slot underneath.
- **Latency on a busy screen:** in the spike a pointer move rebuilds the editor's subtree (memo keeps the rest of the window). If that ever shows up next to a 200-option panel, the next step is already in rune: keep the curve in a shared cell, draw it with `canvas_with_live(&rev, …)`, and have the drag handler `rev.bump()` + `tx.live_only()`. That skips view and layout entirely. The image update (LUT upload + the existing GPU develop) is independent of either.
- **Accessibility:** the plot is a focusable `slider`-role element named "Tone curve"; points are keyboard-reachable through `[`/`]` and arrows. A fork-quality version would expose each point as its own element (role `slider`, value "in 64, out 80") so screen readers list them; with points as absolutely positioned elements, rune's hover/press transitions would also animate them.

### Why app-side
- Everything above uses only public rune API plus G4's helper. No rune internals are touched, so rebases (G9) cost nothing.
- The components are scanner-specific: 0–255 domains, levels semantics, a shared GPU bins buffer, our undo model. A rune-kit `Chart` generalisation would have to carry none of that.
- What *would* be worth a fork/upstream change is small and generic, and nothing here needs it yet: a continuous `hover_x` on `LineChart`, and an `extra(Shape)` hook for custom marks. Not needed for SCAN-LAB.

## 4. Prototype: `spikes/rune-curves-g6/`
- **Files:** `src/spline.rs` (monotone spline + 5 unit tests), `src/curve.rs` (`Curve`, `CurveEdit`, `CurveEditor`), `src/hist.rs` (`Levels`, `Histogram`, `HistRes`, `HistWidget`), `src/hist.wgsl`, `src/main.rs` (demo: both cards, one undo stack, G3 placeholder via `gw::slot`, `memo` around the histogram). Path deps on `third_party/rune` and `spikes/rune-gpu-widget`; own `[patch.crates-io]` block.
- **Status: works, verified headless with `--snap`** (release, `tooling` feature, `-j 6`, no warnings from the spike's code; `cargo test --release`: 5/5 pass). No timed benchmarks were run.
- **Screenshots:**
  - `spikes/screenshots/g6-curves.png`: initial state. GPU bars from the storage buffer (RGB overlay), inputs outside black/white dimmed, blue/red clip corners, markers and level lines drawn **above** the effect slot; master S-curve with the red curve as a ghost and the luminance histogram as a GPU backdrop under the curve; readout of the selected point.
  - `spikes/screenshots/g6-curves-edited.png`: after a scripted session (`--script`, 6 events): drag the middle point up; press on empty space and drag (adds a point, then moves it: the curve dips without overshooting, zero slope at the extremum); double-click a point (deleted); drag the white marker 255→212 (the grey marker kept its relative position); click Undo (white back to 237, "Undo (3) / Redo (1)": **4 gestures made exactly 4 undo entries**); hover (crosshair, "In 90 → Out 121").
- **Not verified:**
  - Ctrl+Z through `AppSpec::on_key`: a scripted `{"type":"key","name":"z","ctrl":true}` didn't undo in the headless replay. The Undo button path (same `State::undo`) works. Check in a real window, or route through a rune keymap/menu action, before relying on it.
  - The tear-off delete (drag > 28 pt outside), Shift fine-drag, Escape-cancel and arrow-key nudges are implemented but weren't scripted.
  - The placeholder → fade-in path in a real window (headless starts ready, as in G4).
- **Gotchas found:** rune has no plain `El::clip()` (only `clip_x`, `clip_soft`, fades); the plots don't need it because everything is drawn inside. Script modifiers are boolean fields (`"ctrl": true`), not a `"mods"` string, for `key` events.
- To rebuild: `cd spikes/rune-curves-g6 && CARGO_TARGET_DIR=$PWD/target cargo build --release -j 6`, copy `dxcompiler.dll` beside the exe (G3), then `target/release/rune-curves-g6.exe --snap out.png`. `target/` was deleted after verification.

## 5. Recommendation
1. **App-side crate `scan-widgets`** with `Histogram` + `HistWidget` (GPU, through the G4 helper) and `CurveEditor` + `Curve` + `Spline`, lifted from the spike. Not a fork component, and no `egui_plot` port.
2. Extend the histogram compute pass: luminance as a 4th channel, and a header with top, total and clip counts, so the plot shader does no per-fragment sums.
3. Curves feed the image as a 1024×4 LUT (master + R, G, B) applied in `view.wgsl` after levels; upload it only when a curve's revision changes.
4. Switch the curve drawing to `canvas_with_live` only if dragging next to a heavy panel feels slow (measure first; frame rate isn't a goal).
5. Later, for polish: points as elements (per-point a11y, hover/press animation), a numeric In/Out field for the selected point (G7's scrub field), and an eyedropper "click the image to add that tone's point".
