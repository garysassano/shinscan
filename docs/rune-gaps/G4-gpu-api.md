# G4: Custom GPU integration ergonomics

**Verdict:** the gap is real but shallow. rune already has every low-level piece (effect slots, the `draw_with` hook, `EffectSite` with the pass format, `GpuHandle`, `Frame::write_buffer`). What's missing is the per-element layer that egui and iced ship. We built it as an **app-side helper crate** (`spikes/rune-gpu-widget/`, 511 lines). It halves the viewer's GPU code: 242 → 126 lines, and `wgpu::` mentions go from 53 to 16. It also folds in G3's rule: no GPU on frame 1, then a fade-in. **One small fork change** is still needed, because a compositor outside rune can't reproduce `Frame::draw_ui`'s preparation. See "Fork change" below.

## What hurt (the spike's `Scan`/`Gpu`, `spikes/rune-viewer/src/main.rs`)

| Pain | Where | Cause in rune |
|---|---|---|
| Explicit bind-group layouts | `Gpu::new`, 2 hand-written layouts | Pipelines are made per target format, and wgpu's auto layouts (`layout: None`) are unique to one pipeline. So a bind group can't serve the window-format and layer-format pipelines both. |
| Per-format pipeline cache | `pipeline()`, two `HashMap<TextureFormat, _>` | An effect inside an isolated layer is drawn into the layer's target, whose format can differ from the window's (`EffectSite::format`, `crates/rune/src/render.rs:405`). rune's own `examples/gpu-compute/src/gfx.rs` carries the same cache. |
| Uniforms written per site inside `draw_with` | `render`, `queue.write_buffer` in the hook | The slot's rect is only known in the pass's coordinates at draw time (`EffectSite::origin`, `size`), so `Params.rect` had to be written there. It also hid a race. `queue.write_buffer` calls all land before the command buffer runs, so the histogram compute pass saw the *image slot's* later write to the same buffer. That was harmless only because both carry the same tone. |
| Manual `prepare` / `draw_with` / fade-stops sequence | `render` | `Frame::draw_ui` (`compose.rs:609`) has no hook variant. Its full sequence uses crate-private calls (see "Fork change"). |
| Own frame timing | `render`, `State::{update_sum,…}` | `Frame` exposes `dt` and `update_ms` only. Nothing times the compositor's parts. |
| Device-key bookkeeping, `release_gpu` | `Scan::gpu`, `render` | Correct and documented (`compose.rs:62`), but each compositor re-implements it. |
| (G3) GPU work on frame 1 | `Gpu::new` in the first `render` | Nothing in rune says "this slot isn't ready yet". G3 hand-rolled a worker and placeholders: `spikes/rune-g3`, `spawn_gpu_worker`. |

egui (`CallbackTrait::prepare/paint`, resources in `callback_resources`) and iced (`shader::Primitive::prepare/draw` with a shared `Pipeline`) both own the frame sequence, store the resources, and make one pipeline for one target format. Neither has rune's isolated layers, so neither needs the per-format cache.

## What rune already offers

- **`El::effect(mark)` slots**, with `effect_data`, opacity transitions and `effect_backdrop`, drawn in painter order inside rune's pass. Opacity, clip and transform already apply (`compose.rs:16-48`).
- **`Renderer::draw_with` / `draw_with_backdrop`**: a hook per slot with an `EffectSite`. The site carries format, origin, size, scissor, `srgb_blend`, `in_layer`, an optional backdrop copy and fade stops (`render.rs:383-439`). After the hook, rune resets the viewport and scissor, so a hook may set its own viewport. rune's tests do exactly that (`render/damaged_effect_tests.rs:99`).
- **`Frame::effect_slots()` / `effect_slot(mark)`**: every slot's window rect and scale *before* the pass. That is what makes a prepare phase possible (`compose.rs:515`).
- **`Frame::write_buffer`**: a buffer write ordered with the encoder's commands, through rune's staging (`compose.rs:502`). It fixes the race above.
- **`DeviceKey`, `release_gpu`, `GpuHandle`**: device identity, device-loss teardown, and building on worker threads (`compose.rs:239-349`).
- **`El::shader(ElementShader)`**: per-element WGSL fragment shaders with ≤256 bytes of uniforms (`el/shader.rs`). rune compiles and caches them itself. **No textures or storage buffers**, so they can't show a 16-bit scan or a GPU histogram. Fine for decoration only.
- **`Compositor::partial_frames` + `Frame::effects_unchanged`**: partial redraws with effect slots.

## API (prototype: `spikes/rune-gpu-widget/src/lib.rs`, `program.rs`)

```rust
// The app's shared GPU resources (like iced's Pipeline / egui's callback_resources), built
// once per device. In a window this runs on a worker thread; headless (--snap), inline.
fn build(b: &Build) -> Res {                     // Build { device, queue, format }
    let view = RenderProgram::new(b.device, "view", &view_wgsl());   // layouts reflected from WGSL
    view.warm(b.device, b.format);               // window-format pipeline now, not on first draw
    let hist = ComputeProgram::new(b.device, "hist", &hist_wgsl(), "accumulate");
    let params = Uniform::<Params>::new(b.device, "view");
    let group = view.bind(b.device, 0, &[params.binding(), tex.clone()]);  // binding order
    …
}

trait GpuWidget<S, R> {
    // Before rune's pass, once per slot: app state, uniforms, compute.
    fn prepare(&mut self, res: &mut R, cx: &mut Prepare<S>) {}
    //   cx.slot (mark, rect, scale, data) · cx.state() · cx.write(&uniform, &value)
    //   cx.encoder() · cx.srgb_blend() · ComputeProgram::dispatch(encoder, groups, [x, y, z])
    // Inside rune's pass at the slot.
    fn draw(&self, res: &R, cx: &mut Draw);
    //   cx.quad(&program, &[&group]): viewport = slot rect in this pass, pipeline for this
    //   pass's format, 4-vertex strip. cx.pass / cx.site for anything else.
}

let host = GpuHost::new(build)
    .widget(IMAGE, ImageWidget).widget(HIST, HistWidget)
    .wake(app.handle())             // worker done → wake → poll
    .on_timing(|s, t: &Timing| …)   // frame, dt, update_ms, prepare_ms, draw_ms, ready
    .animating(bench);
let ready = host.ready();           // Ready: Clone, shared flag
app.compositor(host).run();

// view: an effect slot once ready, else a placeholder with the same size and handlers.
gw::slot(s.gpu_ready, IMAGE, "image", || placeholder()).w_full().grow(1.0).on_drag(…)
// poll: copy readiness into state; on becoming ready, tx.animated(), so the slot's
// Transition::opacity() fades it in.
ready.sync(&mut s.gpu_ready, tx)
```

Design choices:
- **Slot-local coordinates.** `Draw::quad` sets the viewport to the slot's rectangle in the current pass (origin-corrected for isolated layers; wgpu allows off-target viewports). Shaders draw a 0..w×0..h quad, so uniforms no longer depend on where the slot lands and can be written in `prepare`. Writes go through `Frame::write_buffer`, so they're ordered with the compute passes.
- **Reflected layouts.** `RenderProgram`/`ComputeProgram` parse the WGSL with naga (rune's vendored copy), validate it, and build one explicit `BindGroupLayout` per group. Visibility is the stages whose entry points use each binding. One pipeline layout then serves every target format, and bind groups take resources in binding order. Supported: uniform and storage buffers, sampled, depth and storage textures, samplers. Not supported: binding arrays, external textures, dynamic offsets, non-filterable float textures (all marked filterable).
- **Per-format cache** inside `RenderProgram` (`RefCell<HashMap>`). `warm(format)` pre-creates the window format's pipeline on the worker (G3); a layer's format compiles on first use.
- **Not ready = placeholder (G3 §2).** `GpuHost` builds `R` on a worker with clones of device and queue. The worker waits for queued uploads, then sets `Ready`, then wakes the app. Until then the host calls `f.draw_ui()`, and the view shows `gw::slot`'s placeholder, so frame 1 is a CPU frame. On a device change or `release_gpu`, `Ready` drops back to false and the build runs again. Headless builds inline and `starts_ready()` is true, so `--snap` shows the image on its only frame.
- **memo-friendly (G1).** `gw::slot` takes plain values (`bool`, mark, key). Per-frame data flows through `prepare` reading state, never through closures stored in elements. A memoised subtree holding a slot stays valid while its inputs are equal.
- **One shared `R` per host**, not a type map: widgets that share data (the histogram's bins) need no lookups. A reusable widget library would want a type map (egui style). Easy to add later.

## Before / after

Non-blank lines; "GPU code" is everything from the resources struct to the compositor or widget impls, including texture upload (~25 lines, the same in all of them).

| | GPU code | `wgpu::` mentions | Concepts the app handles |
|---|---|---|---|
| rune spike (`Scan`/`Gpu`) | **242** | 53 | layouts ×2, pipeline cache, device key, prepare/draw_with/fade stops, rect per site, timing, `release_gpu` |
| rune + G3 worker (`spikes/rune-g3`) | 318 (incl. ~40 lines of startup marks) | — | all of the above + worker, channel, wake, readiness |
| **rune-viewer-g4** (this) | **126** (incl. worker, placeholder, fade-in) | **16** | resources struct, two `prepare`/`draw` impls |
| egui (`CallbackTrait`) | 151 | — | resources in a type map, prepare/paint |
| iced (`shader::Primitive`) | 160 | — | shared pipeline, prepare/draw, own submit for compute |

The whole viewer goes 540 → 432 lines. The helper crate is 511 lines, written once: reflection 105, programs and uniforms 108, host 298, of which 69 are comments.

Per-widget code is now the same shape as iced's or egui's (`prepare` + one-line `draw`), and shorter than both. The compute pass gets the frame encoder; iced had to submit its own. And the first frame no longer needs the GPU, which neither egui nor iced handle.

## Prototype

- `spikes/rune-gpu-widget/`: the library. It depends on rune, plus naga 30 with `wgsl-in`. It is built through `rune-viewer-g4`, whose manifest carries the `[patch.crates-io]` block (rune's vendored naga included).
- `spikes/rune-viewer-g4/`: spike 2's rune viewer with `Scan`/`Gpu` replaced by `Res` + `ImageWidget` + `HistWidget`, the placeholder and the fade-in. It has its own `[patch.crates-io]` block. The histogram now has its own uniform (`hist_params`), which removes the shared-buffer race.
- **Status: works, verified with `--snap`** (release build, `-j 6`, no warnings from either crate). No timed benchmarks were run.
  - **Rendering:** against `spikes/screenshots/spike2-rune.png`, the image area (2480×1512 px) and the histogram are **pixel-identical** (max difference 0).
  - **Whole frame:** a fresh `--snap` of the untouched `rune-viewer` exe is identical to G4's, every pixel. Both differ from the stored PNG in one strip only, the bottom option rows (x 34–688, y 1887–1976). That strip has no GPU content, so the reference PNG is slightly stale there.
  - **In a window:** the UI shows first, with "Preparing image…" and an empty histogram box. The worker builds in ~190–330 ms, then both fade in.
  - **First snap bug, now fixed:** the first snap showed the placeholder. `poll` copied the `Ready` flag (false) into state before the headless first render built the resources. `Ready` now starts true when headless.
- To rebuild: `cd spikes/rune-viewer-g4 && CARGO_TARGET_DIR=$PWD/target cargo build --release -j 6`, then copy `dxcompiler.dll` beside the exe (G3). `target/` was deleted after verification.

## Fork change (small, recommended)

`Frame::draw_ui` (`compose.rs:609-615`) does:
- `set_fade_stops`;
- `set_element_shaders`, `set_layer_masks`, `set_layer_motion_blurs`;
- `prepare_ui`, the UI-precision upload (`render/upload.rs:516`);
- `draw`.

The middle three and `prepare_ui` are `pub(crate)` (`render.rs:662-674`, `runtime/api/frame.rs:106-112`). A compositor that wants a hook must call the public `Renderer::prepare` + `draw_with` instead. Then **`El::shader`, layer masks and motion blur silently stop drawing** in that window, and the UI upload takes the non-UI precision path. rune's own `gpu-compute` example has the same omission. Our helper inherits it; the spike doesn't use those features yet, so the snap is unaffected.

Fix in the fork, about 15 lines:

```rust
impl Frame<'_, S> {
    /// `draw_ui` that calls `hook` at each `El::effect` slot.
    pub fn draw_ui_with(&mut self, hook: &mut EffectBackdropHook<'_>) {
        let clear = self.rt.clear_color();
        self.ui.set_fade_stops(self.rt.fade_stops());
        self.ui.set_element_shaders(self.rt.element_shaders());
        self.ui.set_layer_masks(self.rt.layer_masks());
        self.ui.set_layer_motion_blurs(self.rt.layer_motion_blurs());
        self.ui.prepare_ui(self.device, self.queue, &mut self.rt.text.atlas, &self.rt.instances, self.size);
        self.ui.draw_with_backdrop(self.encoder, self.target, clear, hook);
    }
}
```

`GpuHost` would then call `f.draw_ui_with(...)` instead of its three-line copy. This one is worth filing upstream as an issue: it's a correctness bug for every compositor, and rune takes no PRs.

## Recommendation

1. **App-side helper crate:** promote `rune-gpu-widget` to a workspace crate (`scan-gpu` or inside `scan-app`), not a fork feature.
   - It depends only on public rune API, plus naga, which rune already vendors.
   - It changes no rune internals, so it costs nothing at fork rebases (G9).
   - The shape is app-specific: one shared resource struct, our quad convention, our readiness rule.
2. **Fork: add `Frame::draw_ui_with`** (above). ~15 lines, no API break. File an upstream issue.
3. **Next, when the real app needs them**, in the crate rather than the fork:
   - a type map for reusable widgets;
   - dynamic-offset uniforms if one mark ever has several live slots (an exit fade beside its replacement currently shares one uniform);
   - `effects_unchanged` support for partial frames (G1-style savings while only the UI changes).
4. Don't use `El::shader` for scan data: no textures or storage buffers. Keep it for decoration.
