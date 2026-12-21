# rune gap register

Shortcomings of rune (our fork base, `third_party/rune` @ `afd6ec0`) seen against egui, iced, Slint, gpui and gpui-ce in spikes 1 and 2 (`docs/DESIGN.md` §9). **Each gap is investigated in its own session.**

Rules for an investigation session:
- Read `docs/DESIGN.md` first (§6, §9), then this file.
- Write findings only into **your own file**, `docs/rune-gaps/<ID>-<slug>.md`, so parallel sessions never edit the same file. Then set your row's status below; don't touch other rows.
- Don't modify `third_party/rune` in place. Any prototype fix goes in a copy or branch you name in your findings.
- Measure before and after with the spike apps (`spikes/rune-viewer`, `spikes/tools/bench_all.sh`). Keep windows restored: see `spikes/tools/run_top.ps1` and the harness note in DESIGN §9.
- Each findings file covers: the root cause (with file:line in rune), options to fix it, an estimate, and a recommendation (fix in fork / work around in app / ignore). If the gap turns out not to exist, say so.
- Frame rate is **not** a goal (DESIGN §6). Judge by what a scanner-app user feels: hitches, latency, startup time, memory, size, and developer effort.

| ID | Gap | Status |
|---|---|---|
| G1 | Big-panel hitch and per-frame UI cost | **done**: [G1-panel-hitch.md](rune-gaps/G1-panel-hitch.md). No fork change needed. App-side: memo per row, tabbed panels, virtual_rows for long lists; move image upload and pipeline setup off frame 1 |
| G2 | Executable size | **done**: [G2-exe-size.md](rune-gaps/G2-exe-size.md). App-side `dist` profile (fat LTO, 1 CGU, strip) + `tooling` only behind a `dev-tools` feature. **opt-level 3** (36.3 MB; G3 measured that `s` at 29.5 MB slows UI commits 6–11%). Never `panic = "abort"`. (Since `7fe7706` the features are picked by hand; `shinscan/Cargo.toml` says why. Keep `cpu-boot` on.) |
| G3 | Slow first frame on Windows (FXC shader compiler) | **done**: [G3-startup.md](rune-gaps/G3-startup.md). App-side: ship `dxcompiler.dll` (14.3 MB, no dxil.dll) and log the active compiler; UI-first startup with GPU setup on a worker and the image fading in. UI visible 570 → ~100 ms warm, 1,124 → ~90 ms cold |
| G4 | Custom GPU integration ergonomics | **done**: [G4-gpu-api.md](rune-gaps/G4-gpu-api.md). App-side `rune-gpu-widget` helper crate (prepare/draw per element, pipelines per format, G3's not-ready + fade-in rule) halves the viewer's GPU code (242 → 126 lines). One small fork change: `Frame::draw_ui_with` (~15 lines) |
| G5 | Widget state boilerplate for large option sets | **done**: [G5-settings-panel.md](rune-gaps/G5-settings-panel.md). App-side `scan-settings` crate: one description per option generates tabbed, memoised rows, owns widget drafts, and handles visibility rules, search, reset and modified dots. 398 layout nodes on the first frame instead of 1,916. No fork change |
| G6 | Interactive plots and curve editor | **done**: [G6-plots-curves.md](rune-gaps/G6-plots-curves.md). rune-kit charts are display-only, but rune has every primitive. GPU histogram with draggable black/grey/white markers and clip indicators, plus a monotone tone-curve editor with undo, built app-side (`scan-widgets`, prototype `spikes/rune-curves-g6/`). No fork change |
| G7 | Check: drag-to-scrub number fields and docking | **closed (no gap)**: [G7-scrub-dock.md](rune-gaps/G7-scrub-dock.md). `NumberField` matches or beats egui's DragValue and suits G5's float rows. `Dock` has split tree, drop zones, resize, maximize and serde; tabbed groups need ~120 lines of app glue. Optional fork polish: torn-out tab ghost |
| G8 | Windows GPU backend choice (DX12 only) | parked (2026-12-10): no DX12 problem seen; resume if one appears |
| G9 | Fork maintenance cost | partial: [G9-fork-workflow.md](rune-gaps/G9-fork-workflow.md) (upstream ~97 commits/day, no API break yet); finish when the fork carries its first change (G4's `draw_ui_with`) |
| G10 | Flat, shadcn/ui-style look (sliders, button gloss) | **done**: [G10-shadcn-look.md](rune-gaps/G10-shadcn-look.md). Fork change (first one; uncommitted, [patch](rune-gaps/G10-shadcn-look.patch)): `Kit::metrics.slider` (`SliderMetrics`), `slider_look` (`SliderLook`) and `sheen` (gloss off for Contrast/Submit buttons and radios); defaults unchanged. ShinScan uses them in `shadcn_sizes`. Not done: kit-wide focus-ring width/offset, slider thumb hover halo |
| G11 | A modal dialog opened from a `Select` pick doesn't focus its text field | open (2026-12-11): ShinScan's "Save as a purpose" dialog (rune-kit `Dialog`, `TextInput` marked `El::autofocus`) opens unfocused, even when opened on the next poll after the menu closed; typing needs a click in the field first. `modal_focus.rs` should send `FocusInitial`; to investigate in its own session |
| G12 | No app-side getter for the window's screen frame | worked around (2026-12-11): `Tx` has `window_maximized` and `Cx` has `window_size`, but the screen origin is only on `Runtime::window_origin`, and at `on_quit` the native window is already gone. ShinScan reads it with Win32 on every `poll` (`app/src/window_frame.rs`). A fork change: `Tx::window_frame()` (normal frame, origin, size, maximized), Windows-only meanwhile |

## G1: Big-panel hitch and per-frame UI cost
- **Evidence:**
  - Spike 2 with 200 options: rune spends 1.8–2.1 ms per frame on view rebuild + layout (~1,900 layout nodes); frame interval 4.0–4.6 ms. egui's whole frame is 1.3 ms; iced's is 2.4 ms.
  - rune's headless first frame with the panel took **~200 ms CPU** (1,916 layout nodes, 630 glyphs, 714 instances). That is a visible hitch when a settings tab opens.
  - Spike 1 also showed a fixed ~0.5 ms in `ui.draw_with`.
- **Others:** Slint `ListView` and gpui `uniform_list` virtualise any list. egui doesn't, yet stays cheap. rune-kit only virtualises Table and Tree.
- **Questions:**
  - Where do the 200 ms and the 2 ms go: view building, taffy layout, text shaping, or instance building?
  - Can rune cache unchanged subtrees, or virtualise a generic `col().scroll()`?
- **Done when:** we have a profile breakdown and a recommended fix with its expected gain.

## G2: Executable size
- **Evidence:** release exe 42 MB, against 11 (iced), 13 (gpui), 14 (egui) and 24 MB (Slint, gpui-ce). Building with `default-features = false` (dropping audio, Ogg, web video, macOS media, hunspell, dbus, X11/Wayland) changed it by only 5 KB, to 42.82 MB. Likely another crate in the graph (rune-kit?) re-enables rune's defaults through feature unification, or the size lives elsewhere.
- **Questions:**
  - What makes up the 42 MB (`cargo bloat`, `cargo tree -e features -i rune`)?
  - What can be dropped without losing animation or UI/UX quality? The user won't trade those for size.
  - Does the release profile matter: `debug = 1`, LTO, `opt-level`, `strip`?
- **Done when:** we have a size breakdown and a recipe that gives a smaller exe with identical UI.

## G3: Slow first frame on Windows (FXC shader compiler)
- **Evidence:** first frame 2.6 s with FXC versus 0.64 s when `dxcompiler.dll` sits next to the exe (our GPU setup: 2,271 ms versus 265 ms). rune's first frame is ~0.5 s, against 0.26 s for gpui.
- **Questions:**
  - Can the fork ship or embed DXC, or find it in the Windows SDK automatically?
  - Can it cache compiled pipelines across runs (wgpu pipeline cache)?
  - What else is in rune's 0.5 s?
- **Done when:** we have a plan for a fast first launch and fast subsequent launches.

## G4: Custom GPU integration ergonomics
- **Evidence:** rune's `Compositor` needed:
  - explicit bind-group layouts;
  - a per-target-format pipeline cache (layers can differ from the window format);
  - uniforms written per site inside `draw_with`;
  - a manual `ui.prepare`, `ui.draw_with` and fade-stops sequence;
  - our own frame-timing plumbing.

  egui's `CallbackTrait` and iced's `shader::Primitive` were simpler: prepare/paint per widget, resources kept by the framework.
- **Questions:**
  - Would a per-element "GPU widget" API on top of `Compositor` (prepare + draw, with the framework holding resources) fit rune?
  - What does that API look like for the image viewer and histogram?
- **Done when:** we have an API sketch and the spike's compositor rewritten against it (prototype).

## G5: Widget state boilerplate for large option sets
- **Evidence:** in rune, each text field, number field and select keeps its state in app state (`TextEdit`, `NumberFieldState`, open-select bookkeeping). 200 options needed parallel state vectors, plus manual syncing when values change from code (the benchmark step). egui needs none of that (immediate mode). In Slint, the model plus callbacks covered it.
- **Questions:**
  - Can a schema-driven settings panel (DESIGN §6) hide this state, by generating the controls and owning their widget state from one option description?
  - Is it a fork feature or an app-side crate?
- **Done when:** we have a design for the settings-panel generator, prototyped on `scan_core::ui::option_specs()`.

## G6: Interactive plots and curve editor
- **Evidence:** egui has `egui_plot` (pan, zoom, hover, draggable points). rune-kit has `LineChart`/`BarChart`, which are display only, as far as we know. A scanner needs an interactive histogram and a draggable tone/curve editor.
- **Questions:** what rune-kit charts can already do, and the cheapest path to a GPU-drawn histogram with markers and a curve editor with draggable control points.
- **Done when:** we have a gap analysis and a component design.

## G7: Check: drag-to-scrub number fields and docking
- **Evidence:** both were listed as egui advantages in DESIGN §6. rune-kit appears to have both: `NumberField` has scrub support, and there's `shell/dock.rs` and `split.rs`. Not yet tried.
- **Questions:**
  - Do they match egui's `DragValue` and `egui_dock` for our use: fine/coarse scrubbing with modifiers, tabbed and dockable panels, saved layouts?
- **Done when:** each is a usable match, or we have a list of missing pieces.

## G8: Windows GPU backend choice (DX12 only)
- **Evidence:** rune is DX12-only on Windows; egui defaulted to Vulkan. No problem seen yet, but driver bugs differ per backend, and spike 1 showed backends are chosen silently.
- **Questions:**
  - Can rune run on Vulkan on Windows, and what is the cost of enabling it?
  - Is it worth having as a fallback for buggy drivers?
- **Done when:** we have a yes/no with effort, and the spike measured on Vulkan if feasible.

## G9: Fork maintenance cost
- **Evidence:** rune takes no PRs, has a single main author and a fast-moving API. Apps must copy the vendored `[patch.crates-io]` block (patched wgpu-hal, naga, winit, parley, accesskit).
- **Questions:**
  - How do we track upstream `dev` while carrying our patches (rebase cadence, patch queue, tests)?
  - How do we keep the vendored patches in sync?
- **Done when:** we have a written fork workflow and a dry run of rebasing onto a newer upstream `dev`.

## G10: A flat, shadcn/ui-style look
- **Evidence (2026-12-10):** the user likes shadcn/ui's styling and found ShinScan's sliders weak. Done app-side in `ui::kit`:
  - Tailwind zinc palette; the primary colour is the text colour (white on dark, near-black on light);
  - Tailwind control sizes (`k.metrics.button/switch/field`, as in rune-kit's own `kit_metrics` test);
  - `c.knob_on` = background colour (a dark knob on the white "on" track);
  - `SwitchLook::flat`;
  - `c.submit_highlight` = transparent.

  Not reachable from the app:
  - the **slider**: track height and knob size are fixed per control size (`slider_metrics`). Its knob uses the same `c.knob` as the switch-off knob, and the track uses `c.layer_03`, which is nearly invisible on zinc-950. shadcn's slider has a 6 pt track on a muted fill, a primary range, and a 16 pt thumb with a background fill and a primary ring;
  - the **Contrast button's gloss**, hard-coded as `light_on(0.2, …)` in `controls/actions.rs`, with no token;
  - other gradients and "depth" effects tied to the macOS-like look.
- **Questions:**
  - A kit-wide "flat" switch (like `SwitchLook`) covering buttons, sliders, knobs and fields?
  - Slider metrics and colours in `k.metrics` (`SliderMetrics`: track height, thumb size, thumb fill, ring) instead of the hard-coded table?
  - What else from shadcn's components ShinScan uses has no equivalent: Select, Popover, Tooltip, focus rings, shadows?
- **Done when:** sliders and buttons can be styled like shadcn's from the app's kit, without forking the controls; side-by-side snaps of ShinScan's panels against shadcn's reference components.

## G11: Dialog autofocus after a menu pick

Seen 2026-12-11 in `shinscan/app/src/purposes.rs`. The Purpose menu's last entry opens a modal `Dialog` whose body holds a `TextInput` built with `.autofocus()`. In headless runs (`--script`: tap the menu, tap the entry, type) the typed text is lost until the field is tapped; then typing, Enter (`on_submit`) and the footer buttons all work. Opening the dialog one poll after the pick (so the menu's focus return to its trigger is done first) didn't help. `runtime/input/modal_focus.rs` sends `FocusOutside` → `FocusInitial` for a newly opened modal unless focus is already inside; `modal_initial_focus` takes the `autofocus` node only if `can_focus` holds, so a dialog still animating in (not laid out in its first commit) may fall back to focusing itself. To check: whether the same happens when the dialog opens from a plain button, and whether a later commit refocuses once the field can take focus.
