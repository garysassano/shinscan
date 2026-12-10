# G10: A flat, shadcn/ui-style look (sliders, button gloss)

Status: **done** (2026-12-10). Fork change in `third_party/rune/crates/rune-kit` (uncommitted in the rune checkout; full diff in [G10-shadcn-look.patch](G10-shadcn-look.patch)). App side in `shinscan/app/src/ui.rs` (`shadcn_sizes`).

## Root cause

- **Slider shape:** `controls/slider.rs:18` (`slider_metrics`) was a fixed table per `ControlSize` (24 pt target, 18 pt knob, 4 pt track at Regular). `RangeSlider` read the same table (`range_slider.rs:231`).
- **Slider colours:** the track was `c.layer_03`, the range `c.bg_accent`, the knob `c.knob` with a 1 pt `c.border_base` border and `elevation.knob` (`slider.rs` `knob_visual`). `c.knob` is shared with the switch's off knob, so an app couldn't give the thumb its own fill. And on zinc-950, `layer_03` is almost invisible.
- **Button gloss:** `ButtonSkin::for_variant` (`controls/actions.rs:87`) hard-codes `sheen: Some([k.light_on(0.2, c.bg_contrast), …])` for `Contrast`. `Submit` (line 98) could only be flattened indirectly, by setting `c.submit_highlight` to transparent. `IconButton` Contrast/Submit and the number pad's action key share these skins.

## Fix (in the fork, defaults unchanged)

New `Kit::metrics` entries, in the existing `Option` = built-in pattern:

| Entry | Type | Default (`None`) | Used by |
|---|---|---|---|
| `slider` | `BySize<SliderMetrics>` (`hit_height`, `track_height`, `thumb`) | `SliderMetrics::kit`: the old table | `Slider`, `RangeSlider` |
| `slider_look` | `SliderLook` (`track`, `range`, `thumb`, `thumb_border`, `thumb_border_color`, `thumb_shadow`) | `SliderLook::kit`: `layer_03` / `bg_accent` / `knob` / 1 pt `border_base` / knob shadow | `Slider`, `RangeSlider` |
| `sheen` | `Option<bool>` | `true` | `Contrast` and `Submit` buttons, icon buttons and number-pad keys sharing those skins, and a checked `Radio` (control light and dot depth gradient) |

Accessors clamp bad values: a negative or non-finite width becomes 0, and `hit_height` is at least the thumb. Switches keep their own `SwitchLook` (which already has `flat`).

Files:
- `src/tokens/metrics/slider.rs` (new, 101 lines);
- `src/tokens/metrics.rs` (3 fields, `sheen()`);
- `src/controls/{slider,range_slider,actions,radio}.rs`;
- `src/lib.rs` (2 re-exports);
- `tests/integration/slider_look.rs` (4 tests);
- `changelog/unreleased/2026-12-10-slider-look-and-sheen.md`.

All files stay under the 800-line cap (`scripts/file-size.sh`: 0 errors).

## ShinScan's use

`shadcn_sizes(k, background, knob, primary, muted)`:
- `metrics.sheen = Some(false)`, which replaces the old `c.submit_highlight = TRANSPARENT` workaround;
- `SliderMetrics { hit_height: 20, track_height: 6, thumb: 16 }` at every size;
- `SliderLook`: muted track (zinc-800 #27272a dark, zinc-100 #f4f4f5 light), primary range (#fafafa / #18181b), a background-filled thumb (#09090b / #ffffff) in a 1 pt primary ring, with the knob shadow.

Note: shadcn v4's thumb is `bg-white` in both themes (v3 "new-york" used `bg-background`). We follow the brief (background fill), which reads as a ring on dark. If we want v4, it is a one-line change (`thumb: hex("#ffffff")`).

## Other depth effects ShinScan's controls show (item 3)

Checked against rune-kit's sources and the snaps. Only three controls draw gradients: buttons (`ButtonSkin.sheen`), radios, and switches. Number pads, color pickers, scroll edges and wheel pickers have none that ShinScan uses. Everything else is shadows and rings, and the app can already restyle those through `k.elevation` (pub fields) and `k.c`.

| Effect | Where | shadcn | Status |
|---|---|---|---|
| Contrast/Submit top light | `actions.rs:87,98` | none | **fixed**: `metrics.sheen` |
| Checked radio light, dot depth gradient | `radio.rs:66,103` | flat | **fixed**: `metrics.sheen` (ShinScan has no radios yet) |
| Switch sheen, knob depth | `switch.rs` | flat | already `SwitchLook::flat` |
| Slider thumb `c.knob` shared with the switch | `slider.rs` | own fill and ring | **fixed**: `SliderLook` |
| Neutral button: drop shadow + `card_border` ring (`elevation.button_neutral`) | `neutral.rs:102` | outline: border + `shadow-xs`; secondary: none | app can override `k.elevation.button_neutral`; looks close to outline already, left as is |
| Field/Select trigger shadow (`elevation.input()`, falls back to `button_neutral`) | `text_input/mod.rs:34` | `shadow-xs` | app-side via `Elevation::with_input`; not changed |
| Popover: `elevation.md` + half-alpha `std_border` | `popover.rs:182` | `shadow-md` + border | already equivalent |
| Focus ring: `focus_ring_state(e, 2.0, 2.0, …)` (2 pt, 2 pt offset, `c.border_focus`) | many controls | 3 px `ring/50`, no offset | **not cheap**: width and offset are literals at each call site (48 `focus_ring`/`focus_ring_state` calls in rune-kit); fields alone have `FieldMetrics::focus_width/offset`. The colour is themable. A kit-wide `FocusRing` metric is a follow-up if the user wants it |
| Slider thumb hover halo (`hover:ring-4 ring/50`) | — | yes | not available: rune tints the thumb with `c.hover`. It would need a hover-only box shadow in `surface_state`; follow-up |

Not seen in the snapped panel (Select menu, Popover open): no gradients in their sources, so none to remove.

## Verification

- `cargo build --release -j 6` in `shinscan/`: passes.
- `cargo test --workspace -j 6` in `shinscan/`: all pass (7 + 17 + 15 + 9 tests).
- rune-kit:
  - new `tests/integration/slider_look.rs`: 4 pass;
  - the whole `--test integration` suite: 532 pass, 4 ignored;
  - doc tests matching `metrics`: 15 pass.
- `--lib` filtered to slider/range_slider/actions/radio/number_pad/switch: 82 pass, 5 fail. **The same 5 fail on pristine `afd6ec0`** (checked by reverting the patch, running them, and re-applying). They are pre-existing Windows failures, not from this change:
  - `actions::ghost_hover_tests::ghost_muted_lights_icon…`: view-commit count;
  - four `number_pad::tests::runtime_*` tests: double key events, column width, focus routing.
- `scripts/file-size.sh`: 0 errors.
- Snaps: `SHINSCAN_DEMO=1` (built-in synthetic test page), `--size 1600x1000`, dark and `SHINSCAN_THEME=light`, side by side in [`docs/ui/g10-shadcn-sliders.png`](../ui/g10-shadcn-sliders.png). The sliders show:
  - 6 pt muted tracks (zinc-800 / zinc-100);
  - primary ranges;
  - 16 pt background-filled thumbs in a 1 pt primary ring.

  Auto, Scan page and Export are flat fills.

## Fork notes

- This is the **first change the fork carries** in `third_party/rune` (G4's `draw_ui_with` is not in the tree). Per G9, this is the trigger to finish the fork workflow (branch `scanlab/main`, patch export).
- The change sits **uncommitted in the rune checkout**; [G10-shadcn-look.patch](G10-shadcn-look.patch) holds the full diff, new files included. It applies with `git apply` at `afd6ec0`.
- The register's "don't modify `third_party/rune` in place" rule was waived for this gap by its brief (scope: the rune fork).
- Upstream: purely additive. `Metrics` already has `pub(crate)` fields, so apps can't build it as a literal and adding pub fields breaks nothing. It is a candidate upstream issue (filed by the user, per G9).
