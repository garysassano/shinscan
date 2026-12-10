# G3: Slow first frame on Windows

Investigated 2026-12-10, rune @ `afd6ec0`, wgpu 30.0.2, NVIDIA RTX 5080 (driver shader cache on), 160 Hz.

**Verdict:** fix it **app-side**; no fork change is needed.
1. Ship `dxcompiler.dll` beside the exe. That alone is the difference between a 2.7 s and a 0.57 s first frame.
2. Keep compositor slots out of the first frame and build our GPU resources on a worker thread. rune then shows its CPU-painted first frame without waiting for the GPU. **The UI appears ~0.1 s after launch instead of ~0.58 s (warm) or ~1.14 s (first launch).** The image fades in when it's ready.

## Method

- Prototype: `spikes/rune-g3/`, a copy of `spikes/rune-viewer`, same features (`tooling`), same release profile.
  - `SCANLAB_G3=base` is the spike as it was: image made in `main`, our GPU setup inside the first `Compositor::render`.
  - `SCANLAB_G3=defer` is the fix (see "Prototype").
  - `SCANLAB_G3_QUIT=<s>` quits after that many seconds and prints every startup mark: rune's own `rune::marks::marks()` (rune records ~70 of them: `gpu.adapter`, `frame.first.presented`, `window.uncloaked`…) plus ours (`g3.*`), as ms since `main`. Our setup steps also print their own timings.
  - `SCANLAB_G3_SALT=<n>` makes our WGSL unique, to force a driver-cache miss for our pipelines only. Not needed in the end: see "cold" below.
  - `SCANLAB_G3_DXC=<path>` calls `rune::set_dxc_path`.
- Runs: `spikes/rune-g3/run.sh EXE "ENV=…"`, a wrapper around a copy of `spikes/tools/run_top.ps1` that also prints the `[g3]` lines. One run at a time; builds with `-j 6`.
- **Pre-main:** 13 ms (process creation to `main`, measured with `GetProcessTimes`, exe started from bash). Under PowerShell's `Start-Process` the same number reads ~200 ms, also for a 7-ms hello-world exe, so that is harness overhead. Tables below are **ms since `main`**; add ~13 ms for time since launch.
- **What "cold" means here.** NVIDIA's DX12 shader cache is keyed by the **exe path**:
  - An exe at a new path pays the driver compile for every pipeline: rune's own warm-up 340 ms instead of 11 ms, and our histogram pipeline 240 ms instead of 100.
  - A rebuild at the same path stays warm.

  So "cold" = first launch of a freshly installed app (or after a driver update or cache clear), reproduced by copying the exe to a new folder. "Warm" = every later launch. The OS file cache was warm in all runs. A post-reboot launch also reads ~57 MB (exe + DXC) from disk: not measured, as flushing the cache needs admin.
- Numbers are single runs; run-to-run spread was about ±20 ms warm.
- This machine runs a third-party GPU/FPS overlay that hooks D3D processes. It is visible in `spikes/rune-g3/defer.png`. It was active in every run, so comparisons are fair, but absolute device-creation times may be a little high.
- `SCANLAB_G3_PREWARM=1` compiles a trivial pipeline before ours. It was used once, to separate DXC's start-up from its compile time.

## Startup breakdown (spike as is, `base`, DXC beside the exe)

ms since `main`.

| Step | Warm (2nd launch) | Cold (1st launch) | Whose |
|---|---|---|---|
| Synthetic 358 MB image made (rayon) | 0 → 99 | 0 → 99 | spike only: a real launch has no image yet |
| App init, event loop, window created | → 114 | → 115 | app + rune |
| First UI frame built on the CPU (layout, shaping 272 strings, glyph raster) | → 129 (15) | → 133 (18) | rune |
| …but not shown: `cpu_first.needs_gpu = Effect` (our histogram slot) | | | |
| GPU instance | → 139 (10) | → 145 | rune / wgpu |
| GPU adapter: DXGI enumeration, D3D12 driver load | → 289 (**150**) | → 338 (**190**) | driver |
| GPU device | → 312 (23) | → 362 (24) | driver |
| rune's own pipelines (precompiled DXBC, driver PSO compile) | → 323 (11) | → 702 (**340**) | rune / driver |
| **Our compositor setup on frame 1** | → 543 (**220**) | → 1,098 (**395**) | **app** |
| — 358 MB texture upload queued | 59 | 59 | |
| — histogram compute pipeline (naga → HLSL → DXC → PSO) | **100** | **240** | |
| — texture creation, naga, bind groups | 16 | 26 | |
| — image and histogram render pipelines (made lazily in `draw_with`) | 20 | 47 | |
| — the rest of the frame (rune `prepare`/draw, histogram dispatch) | ~23 | ~24 | |
| Present, GPU handover, window uncloaked: **first thing the user sees** | **570** | **1,124** | |

Same, with **FXC** (no `dxcompiler.dll` beside the exe):

| | Warm | Cold |
|---|---|---|
| Histogram compute pipeline | **2,227** | 2,352 |
| Render pipelines | 40 | 74 |
| Window first shown | **2,698** | **3,234** |

Where the time goes:
1. **FXC is the 2 s.** FXC takes 2.2–2.4 s on one shader: our histogram compute shader (workgroup atomics and loops). Nothing caches FXC's output across runs, so this is paid on every launch.
   - DXC needs ~100 ms for that shader warm. That is DXC's own compile, not start-up: a trivial pipeline compiled first (`SCANLAB_G3_PREWARM=1`) takes 3–17 ms and leaves the histogram at 98–99 ms.
   - Each render pipeline (vertex + fragment) takes 8–12 ms.
   - Cold, the driver's PSO compile adds ~140 ms on top.
2. **Our own frame-1 setup** is the biggest piece with DXC: 220 ms warm, 395 ms cold.
3. **rune's CPU-first startup is defeated by our effect slots.** rune paints frame 1 on the CPU and shows it before any GPU exists (`CpuFirst::Auto`, `crates/rune/src/window/cpu_first.rs`), *unless* the frame needs the GPU. Our `effect(HIST_SLOT)` does (`note cpu_first.needs_gpu.element = kit-root/hist`). So the window stays cloaked through the whole GPU chain: ~190 ms of D3D12 startup + rune pipelines + our setup.
4. **The GPU chain itself** costs ~200 ms warm and ~560 ms cold before we get a device. That is mostly driver: the D3D12 user-mode driver loads during adapter enumeration, plus PSO compiles when the cache is cold.
5. rune's own CPU work is small: ~15 ms event loop and window, ~15–18 ms first UI build.

## Fix options

| Option | Where | Gain (warm / cold) | Cost | Verdict |
|---|---|---|---|---|
| **Ship `dxcompiler.dll` beside the exe** | packaging | −2.1 s / −2.1 s (measured) | +14.3 MB file. Nothing else: see "DXC" below | **Do** |
| Embed DXC in the exe, unpack to a cache folder on first launch, `rune::set_dxc_path` | app | same as above | exe +14.3 MB; a one-off ~15 MB file write (est. 10–20 ms) on first launch | Only for a single-file build |
| `static-dxc` (wgpu → `mach-dxcompiler-rs`, DXC linked into the exe) | fork | same as above | rune's `pick()` would need a `StaticDxc` branch. The build downloads a prebuilt static library; exe grows ~15–20 MB (est.) | No: the fork change and the download buy nothing over the DLL |
| Find DXC in the Windows SDK (`…\Windows Kits\10\bin\<ver>\x64\dxcompiler.dll`) via `set_dxc_path` | app | as above, on machines with the SDK | Users don't have the SDK | Dev convenience only: copy it in a build step instead |
| Have the fork pick DXC automatically | fork | — | rune already does: `dxcompiler.dll` beside the exe is picked by full path (`crates/rune-gpu/src/dx12_compiler.rs`), and `set_dxc_path` covers other places | Already there |
| **UI first: no compositor slot in frame 1; our GPU setup on a worker thread; image fades in** | app | **UI visible 570 → ~100 ms warm, 1,124 → ~90 ms cold** (measured, below). Image appears at about the same time as before | ~90 lines in the spike | **Do** |
| Precompile our WGSL to DXIL at build time and load it with `create_shader_module_passthrough` (rune does this for its own shaders, `crates/rune/src/render/dxbc.rs`) | app | worker 235 → ~120–135 ms warm (est.: the ~100 ms histogram compile and ~15 ms of render-pipeline compiles go; PSOs stay driver-cached). Cold: −~115 ms (est.); no shader compiler is needed at all for our shaders | A build step (naga → HLSL → `dxc.exe`), plus a freshness check like rune's `regen_dxbc` | Later, if image-ready time ever matters |
| Upload the image and compile pipelines on two threads | app | worker 235 → ~165 ms (est.: max instead of sum of 72 + 120) | Trivial | Cheap; do it in the real compositor |
| Persistent `wgpu::PipelineCache` | — | 0 | wgpu 30 implements it on Vulkan only. rune wires it up only on Linux/Android (`render/pipelines/cache.rs:818`), and `Frame::pipeline_cache()` returns `None` on Windows | Not available on DX12. The NVIDIA driver cache already does this job for PSOs, per exe path. What nothing caches is the HLSL → DXIL compile, which the precompile row covers |
| Start the GPU (adapter, device) in parallel with the CPU frame instead of after it (`gpu.window.start` comes ~20 ms after `frame.first.done`) | fork | image −~60–100 ms (est.). UI time unchanged, since the CPU frame is already up | Small change in rune's window startup | Not needed: the image isn't on the startup path in the real app |
| Trim rune's own CPU startup | fork | ≤ 30 ms total available | | Nothing worth trimming: event loop + window ~15 ms, first UI build ~15–18 ms |

### DXC: what shipping it takes
- **One file:** `dxcompiler.dll`, 14,316,920 B, v1.8.2502.11, from the Windows SDK 10.0.26100 (`C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\`). The spikes already use this copy.
- **No `dxil.dll`:** wgpu-hal 30 (rune's vendored copy) loads only `dxcompiler.dll` and never `dxil.dll`, and the pipelines in all runs compiled and drew correctly without it.
  - The SDK has `dxil.dll` (1.5 MB) if a future DXC/wgpu ever wants it.
- **Redistribution:** the same DLL ships in Microsoft's DirectXShaderCompiler GitHub releases, which are meant for redistribution with apps. For this personal app, licensing is moot anyway.
- **Selection is safe:** rune uses DXC only by absolute path beside the exe (never via `PATH`), and falls back to FXC silently. **A missing DLL is a silent 2 s regression,** so a startup check should log which compiler is active. Today rune doesn't note it in `marks::notes()`.
- **Build step:** a `build.rs` or xtask copies it from the SDK next to the built exe (`target/<profile>/`). The installer or zip includes it.

## Prototype: UI first, image streamed in (`SCANLAB_G3=defer`)

`spikes/rune-g3/src/main.rs`, all app-side:
- **`main`:** makes the image on a background thread instead of before `App::run`. In the real app the image comes later from the scanner anyway.
- **`view`:** until `image_ready`, puts a placeholder ("Preparing image…") where the image slot goes, and an empty 100 px box where the histogram goes. That avoids a layout jump. Frame 1 has no `effect`, so rune's CPU-first path paints and shows it at once.
- **`Compositor::render`:** on its first call (after rune hands over to the GPU), spawns `spawn_gpu_worker` with clones of `wgpu::Device` and `wgpu::Queue`. The worker:
  - waits for the image;
  - does the same `Gpu::new` (texture upload, modules, histogram pipeline);
  - **pre-creates the two render pipelines for the window format** (before, they were made lazily inside `draw_with`);
  - submits and waits until the 358 MB copy has executed;
  - sends the `Gpu` over a channel, sets a flag and calls `AppHandle::wake()`.
- **`poll`:** sees the flag, sets `image_ready` and calls `tx.animated()`. A wake-caused commit is otherwise instant, so this is what lets the slots' `.transition(Transition::opacity())` fade the image and histogram in.
- Until the `Gpu` arrives, the compositor draws the UI only.

### Before / after (ms since `main`; add ~13 ms for since launch)

| | Before (`base`) | After (`defer`) |
|---|---|---|
| **2nd launch (warm), UI visible** (`frame.first.presented`) | **570** | **85–106** |
| 2nd launch, image visible | 570 | 537–556 |
| **1st launch (cold, new exe path), UI visible** | **1,124** | **87** |
| 1st launch, image visible | 1,124 | 1,085 |
| FXC (no DLL), 1st launch: UI / image | 3,234 / 3,234 | 106 / 3,217 |
| Our GPU work on the UI thread, frame 1 | 220 ms (cold 395) | **< 1 ms** |
| Worker, warm: upload 72 + histogram pipeline 100 + render pipelines 20 + wait 6 | — | 235 ms (cold 403) |

- The window is uncloaked at 48–83 ms, and `frame.first.presented` (window shown and activated) follows at 85–106 ms.
- Frame 1 is now a CPU frame, independent of the GPU, the driver cache and the shader compiler. That is why first and second launch look the same.
- The image arrives no later than before, cold or warm. The GPU chain (adapter, device, rune warm-up) is unchanged; our setup just moved off the critical path. Precompiled DXIL and the parallel upload above would bring it in by a further ~100–150 ms.
- The defer runs also generate the synthetic image with rayon on all 16 cores in parallel with startup. That slows the UI thread a little (`loop.built` at 44 ms instead of ~9). A real launch has no such load, so the UI should come up a bit sooner still.

## G2 follow-up: does `opt-level = "s"` cost CPU?

**Yes, a little: 6–9% on every UI commit and ~11% on a panel open. Use `opt-level = 3` in `dist`.**

**Setup:**
- G1's bench app (`spikes/rune-g1` sources, copied to the scratchpad with absolute paths; rune features `tooling` + `frame-profile`, variant `SCANLAB_G1=base`), built three ways:
  - `release`: the spikes' profile (O3, 16 CGUs, no LTO);
  - `dist`: G2's recipe (fat LTO, 1 CGU, `opt-level = "s"`, strip);
  - `dist3`: the same with `opt-level = 3`.
- G1's harness (`run_g1.ps1`): `SCANLAB_BENCH=5`, modes `ui` (one option changes per frame, panel shown) and `open` (panel toggled every 30 frames).
- Two rounds, interleaved, one run at a time.

| | `release` | `dist` (`s`) | `dist3` (O3) |
|---|---|---|---|
| Exe (with `tooling` + `frame-profile`) | 43.0 MB | 31.0 MB | 38.4 MB |
| Exe without `tooling` (G2's numbers) | 40.6 MB | **29.5 MB** | **36.3 MB** |
| Steady frame, `ui` mode (update + render), rounds 1 / 2 | 2.43 / 2.40 ms | **2.58 / 2.57** (+6.5%) | 2.42 / 2.39 |
| — of which update (view + layout + commit) | 1.80 / 1.77 | **1.95 / 1.95** (+9%) | 1.77 / 1.77 |
| Panel-open frame, mean of later opens | 6.20 / 5.91 ms | **6.73 / 6.71** (+11%) | 5.82 / 5.87 |
| Steady frame, panel shown, `open` mode | 2.34 / 2.35 | 2.52 / 2.52 | 2.34 / 2.34 |
| Clean build time, `-j 6` | 1 m 57 s (deps partly cached) | 5 m 43 s | 7 m 04 s |

- `s` makes rune's view, commit and layout code ~0.15 ms slower per commit and the panel open ~0.6 ms slower. On its own that's invisible, but it moves the 200-option panel open from just under a 160 Hz refresh (6.25 ms) to just over it.
- Fat LTO at O3 is as fast as `release` and ~2% faster on panel open.
- GPU work (render 0.62–0.64 ms) is unaffected.
- First-frame CPU was within noise across all three.
- The user ranks UI/UX and feel above size, so the 6.8 MB that `s` saves isn't worth a consistently slower UI.
- **Verdict: `[profile.dist]` with `opt-level = 3`** (fat LTO, `codegen-units = 1`, `strip`), 36.3 MB. Revisit `s`, or per-crate opt-levels, only if size ever becomes a requirement.

## Recommendation

**App-side, no fork change:**
1. **Ship `dxcompiler.dll` (SDK 10.0.26100, 14.3 MB) beside `shinscan.exe`.** No `dxil.dll` is needed. A build step copies it into `target/<profile>/`. Log the active DX12 compiler at startup, so that losing it (a silent +2 s) shows.
2. **UI-first startup** in the real compositor, as prototyped:
   - no `effect` slot until its GPU resources exist;
   - the image upload and our pipeline compiles on a worker;
   - pipelines pre-created for the window format;
   - wake via `AppHandle`, with a fade-in through `tx.animated()` and `Transition::opacity()`.

   The rule for every GPU widget (histogram, curves, later effects): its first frame must not need the GPU. Otherwise rune's CPU-first startup is lost for the whole window. This belongs in the G4 "GPU widget" API design: a widget declares "not ready" and shows a placeholder.
3. Later, only if image-ready time matters: precompile our WGSL to DXIL (passthrough), and upload in parallel with the compiles.
4. **G2: use `opt-level = 3` in the `dist` profile, not `"s"`** (see above).

**Fork: nothing required.**
- Two optional upstream-able niceties:
  - note the chosen DX12 compiler in `marks::notes()`;
  - start the background GPU init in parallel with the CPU frame (image −~60–100 ms).
- Neither is worth fork churn now.
- A persistent pipeline cache isn't possible on DX12 in wgpu 30, and the NVIDIA driver cache already covers PSOs.

## Reproducing
- `spikes/rune-g3/` keeps the sources, `run.sh`, `run_g3.ps1` and `defer.png`. Its `target/` was deleted after the runs.
- To rebuild: `CARGO_TARGET_DIR=<own dir> cargo build --release -j 6`, then copy `dxcompiler.dll` from the SDK beside the exe.
- Examples:
  - `run.sh <exe> "SCANLAB_G3=base;SCANLAB_G3_QUIT=3"`
  - `run.sh <exe> "SCANLAB_G3=defer;SCANLAB_G3_QUIT=4"`
  - For a first-launch (cold) run, copy the exe (with or without the DLL) to a folder it has never run from.
