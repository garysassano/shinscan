# G7: Drag-to-scrub number fields and docking (rune-kit vs egui)

**Status: gap closed.** No fork work is required for either feature.
- Scrub fields: rune-kit's `NumberField` already matches egui's `DragValue` and beats it in several places.
- Docking: rune-kit has the split-tree model, drop zones, resizing, maximize and serde. Tabbed groups and tab-to-dock dragging need about 120 lines of app-side glue, which the spike proves out.
- One optional fork polish item: a ghost for a torn-out tab. Details below.

Spike: `spikes/rune-scrub-dock-g7/` (debug build, rune @ `afd6ec0`, path deps, rune's `[patch.crates-io]` block). Verified headlessly with rune's `--script` + `--snap`/`--tree` (`scripts/scrub.json`, `scripts/dock.json`). No timed benchmarks.

## 1. Scrub fields: `NumberField` vs egui `DragValue`

Code: `third_party/rune/crates/rune-kit/src/controls/number_field/mod.rs`. Scrub state machine: `crates/rune-headless/src/number_field/scrub.rs`.

| Feature | egui `DragValue` | rune-kit `NumberField` | Verified in spike |
|---|---|---|---|
| Drag to scrub | Yes, whole widget | Yes, opt-in. `.scrub_whole_field(true)` = egui style. `.scrub(true)` + `.prefix("X")` = Blender-style prefix handle that also works while focused. | Exposure 0 → **0.25** (100 pt drag, step 0.01, 4 pt/step). Crop X via prefix handle 5 → **6.5**. |
| Speed | `.speed(per pt)` | `.scrub_rate(pt per step)` × `.step()` | yes |
| Fine modifier | Shift = slower | **Alt = 0.1×** (`scrub.rs:123`) | Film base R 0.85 → **0.851** (Alt, step 0.001) |
| Coarse modifier | none | **Shift = 10×** | Gamma 1.8 → **2.80** (Shift, 40 pt) |
| Modifier change mid-drag | jumps | No jump (integrates deltas, `scrub.rs:5`) | – |
| Click vs drag | click enters text edit | 3 pt dead zone (`SCRUB_DEAD_ZONE`); click focuses the editor | Tap gamma, select all, type `2.2`, Enter → **2.2** |
| Escape during drag | no | **Cancels and restores the start value** (`ScrubPhase::Cancelled`) | Mid-drag value 0.5 → Esc → **0.25** (`shots/scrub-3.25.png` shows mid-drag) |
| Scrub lifecycle callbacks | `drag_started/stopped` on Response | `on_scrub(value, Began/Changed/Ended/Cancelled)`, good for one undo step per drag | Scrub log panel shows began → changed → ended |
| Keyboard stepping | arrows while focused | Up/Down = `step`, PageUp/Down = `page_step` (default 10×), optional −/+ stepper buttons, AccessKit Increment/Decrement | Passes 1 → Up, Up, PgUp, PgUp → **16** (clamped) |
| Range / clamping | `.range()` clamps | `.range()/.min()/.max()`: clamps on scrub, step and commit; out-of-range typing stays editable until Enter/blur | dpi scrubbed −600 pt → **50** (min); Crop Y typed `999` + Tab → **216** (max) |
| Unbounded | yes | yes (no range) | Offset typed `-1234.56` → **-1234.6** (1 dp) |
| Prefix / suffix (units) | `.prefix()/.suffix()` | `.prefix()/.suffix()`, drawn muted; suffix is also a scrub target | EV, dpi, mm, px |
| Decimals | `min/max_decimals`, `fixed_decimals` | `.decimals(n)`, `.integer()`, `.fixed_decimals(true)`, locale `decimal_separator`, `alternate_decimal_separator` | yes |
| Custom formatting / exact values | `custom_formatter/parser`, hex/binary | `NumberFieldCodec` trait; `Int64Codec`, `Uint64Codec`, `FixedDecimalCodec` (no f64 drift) | not exercised |
| Empty value | no | `None`, distinct from 0 (`allow_empty`) | – |
| Externally driven value | immediate mode | `.controlled_value(v)` / `.controlled_text()`: syncs when idle and never clobbers a draft | not exercised (G5 needs it) |
| Smart rounding to "nice" values | `smart_aim` | Rounds to `decimals`/step precision only | – |
| Logarithmic scrub | no (Slider only) | no | – |
| Infinite drag (cursor wrap/lock) | no | no. rune has `El::pointer_lock`, but `NumberField` doesn't use it | – |
| Accessibility | basic | `role=spinbutton`, AccessKit SetValue/Increment/Decrement | – |

**Missing (all optional, none needed for the app):**
1. Infinite scrub via `pointer_lock` (Blender style). About half a day in the fork. Low priority.
2. Nonlinear (log) scrub mapping, e.g. for dpi. About half a day. Low priority; Shift ×10 covers it.
3. Quirk: `.fixed_decimals(true)` pads only on commit or step. An initial `1.8` shows as `1.8` until edited (`shots/default.png`). Workaround: seed the state with formatted text, or use `controlled_text`.

**For G5 (settings generator float rows):** yes, it fits. Use:

```rust
NumberField::new(&state)
    .scrub_whole_field(true)
    .range(min..=max)
    .step(..)
    .decimals(..)
    .suffix(unit)
    .controlled_value(v)
    .on_change(..)
    .on_scrub(..)
```

- It shows the value at rest, which fixes G5's "Slider value_text not drawn" issue.
- It scrubs with fine/coarse modifiers.
- `on_scrub` phases let the generator group a drag into one undo entry.
- It still needs one `NumberFieldState` per row. G5 already keeps those in `nums: HashMap<usize, NumberFieldState>`.

## 2. Docking: `Dock` + `TabStrip` vs `egui_dock`

Code:
- `rune-kit/src/shell/dock.rs`: `Dock` view, drop preview, payload drop.
- `rune-headless/src/dock.rs`: `DockLayout<Id>` split tree, `dock_at_leaf/root`, swap, remove, maximize, sanitize, serde.
- `shell/split_pane.rs`: dividers.
- `shell/tab_strip.rs`: tabs, reorder, tear-out.

The headless doc says it outright: leaves hold a single `Id`, and "apps that want tabbed panes represent a tab group with a single Id" (`rune-headless/src/dock.rs:3`). The spike does exactly that:
- each leaf is a group id;
- each group renders a `TabStrip`;
- tabs drag between areas via the strip's tear-out (`on_tear_move`/`on_tear_out`);
- the app resolves the target with rune's own `hit_test_leaf` / `hit_test_outer_edge` and feeds it to `Dock::hovered()` for the preview overlay.

| Feature (scanner needs: preview, options, histogram/curves, queue) | `egui_dock` | rune-kit | Verified in spike |
|---|---|---|---|
| Split tree with nested H/V splits | `DockState` / `Tree` | `DockLayout<Id>` / `DockNode` | 4 panes, 6 panels (`shots/default.png`) |
| Tabbed panels per area | Built in | App composes `TabStrip` per leaf (spike `group_view`, ~65 lines). Spring-animated reorder, overflow scroll, close buttons, a11y roles. | yes |
| Reorder tabs within an area | yes | yes, built into `TabStrip` (`on_reorder`) | – |
| Drag a tab to another area's centre (join its tabs) | yes | App: tear-out + `resolve_target` + `apply_drop` (~80 lines) | Curves → Log group (`dock-2.9.png` preview, `dock-4.1.png` result) |
| Drag a tab to an area's edge (split) | yes, with overlay | `DockLayout::dock_at_leaf` + `DockDropPreview` overlay | Queue → bottom of Preview (`dock-1.7.png` overlay, `dock-2.2.png` result) |
| Dock to the window's outer edge | yes | `dock_at_root` + `hit_test_outer_edge` | Histogram → right edge (`dock-4.1.png` overlay, `dock-4.5.png` result) |
| Resize splits | yes | `SplitPane` dividers via `on_ratio_change`; double-click reset; min pane size; keyboard steps | Root divider dragged −200 pt (`dock-0.8.png`) |
| Close / reopen panels | close built in; reopen app-side | `TabItem::closable` + `on_close`; reopen app-side (toolbar buttons) | Options closed → "+ Options" button (`dock-6.4.png`) |
| Maximize a pane | not built in | `DockLayout::toggle_maximize`; split tree kept | Double-click tab → full dock (`dock-5.3.png`), again → restored |
| Save / restore layout | serde on `DockState` | serde on `DockLayout` (rune-kit `serde` feature) + app's group map | Save → close/reset → Restore gives the saved tree (`dock-7.6.png` reset, `dock-8.3.png` restored) |
| Floating / undocked panels | in-area floating windows | Tear-out gives `screen_point` for a native window, plus cross-window payload drags (`Dock::on_pane_drop`) | not exercised |
| Drag ghost of the torn tab | yes | **Missing:** the torn tab isn't drawn under the pointer inside the window (`dock-1.7.png`). The strip assumes tear-out opens a new OS window. | observed |
| Animation | none | Tab reorder springs, matched-tab transitions, preview overlay | – |

**Integration gotchas found** (cost time, not features):
- A `TabStrip` in a `col()` grows to half the leaf. Needs `.grow(0.0).h(34.0)`.
- `Dock`'s leaf wrapper centres its child; `h_full` didn't stretch the group column. Fixed with `.pin(0,0,0,0)`.
- Tabs without `.icon()` draw an empty bordered mark, and the active tab's close slot reads as a dark square at rest (`default.png`). Give every panel an icon.
- Debug builds of rune overflow Windows' 1 MB main-thread stack (`--snap` crashed). The spike's `build.rs` links the bin with `/STACK:33554432`. The app will need the same.

**Missing pieces:**
1. **Workspace glue (app side, not fork).** Tab groups per leaf, tear-to-dock targeting, close/reopen registry, saved-layout struct. The spike's `group_view`, `resolve_target`, `apply_drop`, `take_panel`, `drop_empty_groups`, `reopen`, `save_layout`, `restore_layout` and `SavedLayout` total about 200 lines. Lift them into the app as a `Workspace` module.
2. **Torn-tab ghost (optional fork polish, ~0.5–1 day).** Either:
   - give `TabStrip` an in-window drag preview while torn (reuse `El::drag_preview` from `app_drag.rs`); or
   - make tabs payload drags (`TabItem::drag_out(true)` + `.decorate(|e, _| e.drag_payload(id))`) and use `Dock::on_pane_drop`, which already has the preview. That route then loses the built-in in-strip reorder, so it needs `TabDragState::set_incoming`.
3. Not tested, worth checking when the workspace lands: Escape during a tear (the strip puts the tab back, but the app's `hover` may need clearing) and dropping into a strip at a specific index.

## 3. Recommendation

- **Scrub fields: gap closed; use as-is.** Make `NumberField` with `scrub_whole_field` the standard float control, including G5's generated rows. Update DESIGN §6: drag-number fields are no longer a fork item.
- **Docking: gap closed at the framework level.** Build the scanner workspace app-side from the spike code. Treat the torn-tab ghost as an optional polish item for the fork backlog, not a blocker. Remove "Docking/tabbed panels" from the §6 fork list, and note the `/STACK` link flag for Windows debug builds.

## Screenshots

All in `spikes/rune-scrub-dock-g7/shots/` (2800×1720 px, window 1400×860 pt at scale 2):

| File | What it shows |
|---|---|
| `default.png` | Default layout: Preview \| Options+Queue / Histogram+Curves, Scrub log |
| `scrub-0.65.png` | After the first exposure scrub |
| `scrub-3.25.png` | Mid-drag before Escape: Shift and Alt results visible, scrub phase log |
| `scrub-8.0.png` | Final values after typing, stepping and clamping |
| `dock-0.8.png` | Root split resized |
| `dock-1.7.png` | Queue tab torn out, bottom-edge drop preview on Preview |
| `dock-2.2.png` | Queue docked below Preview |
| `dock-2.9.png` | Centre preview on the Log group |
| `dock-4.1.png` | Outer right-edge preview |
| `dock-4.5.png` | Histogram docked on the right edge |
| `dock-5.3.png` | Preview maximized |
| `dock-6.4.png` | Options closed, reopen button shown |
| `dock-7.6.png` | Layout reset to default |
| `dock-8.3.png` | Saved layout restored |

Reproduce:

```sh
cd spikes/rune-scrub-dock-g7
cargo build -j 6
target/debug/rune-scrub-dock-g7 --script scripts/dock.json --snap out.png --at 1.7
```
