# ShinScan — Current Spec & Architecture

Single source of truth for **what ShinScan is today**. Historical research, spikes, and superseded UI iterations live in [DESIGN.md](DESIGN.md).

## 1. Core Product Principles
- **Full-Rust native desktop app** on **pure upstream Rune** (`third_party/rune`, zero fork patches).
- **Non-destructive by construction:** Every acquired scan or opened file is an immutable `Arc<Image16>` original paired with `SourceFacts` (effective DPI + provenance, native bit depth, color model, and route). All adjustments live on a typed per-page recipe and are applied on export or live on the GPU; kept originals are written and CRC32-verified into a dedicated Originals folder (`<Folder>/Originals/<YYYY/MM/DD/session>/`) with a `captures.json` index.
- **Scan first, identify & adjust afterward:** Opened files start as `Kind::Raw` (`opts: None`) in the **Identify** workspace, while live non-film scanner captures auto-identify once on their first render (reversible via any manual type choice). Scanner capture settings never mutate existing pages.

## 2. Workspaces (Top Bar, Left to Right)
1. **Scan** (`ws-scan`): Scanner picker, source, Scan resolution, bit depth (filtered to valid per-profile `(mode, bit_depth, resolution)` combinations), feeder options, capture presets, and Scan / Preview / Open actions (always captures Color when supported so every page keeps its full RGB original).
2. **Identify** (`ws-identify`): Document type gallery (sets size priors and suggested defaults while preserving manual overrides) and multi-item flatbed splitting ("One item" vs "Several").
3. **Crop and rotate** (`ws-crop`): Input extent readout (with `assumed` DPI label whenever file metadata lacked a valid density) and item geometry (Turn pages upright, Crop to page edges, Straighten pages, unframed Center content). Rotation always runs before sheet placement.
4. **Clean up** (`ws-clean`): Manual cleanup tools (Heal, Eraser, Rectangle, 4 corners), Paper switches (Clean up, Dust & specks, Rust & stains, Grayscale, Clean-up strength), and Filters (Descreen, Grain, Sharpen).
5. **Light and color** (`ws-light`): Live GPU histogram + draggable levels markers, Redactions list, Color (Auto, Reset, White/Grey/Black samplers), Tone sliders (Brightness, Black point, White point, Midtones, Reset all, Copy to all), Tone curve (RGB/R/G/B), Film controls (when film/inverted).
6. **Page layout** (`ws-layout`): Output sheet size (A4 / A5 / No frame / Presets / Custom mm), **PDF & canvas mode** (`Embed on sheet` vs `Blend onto white`), Orientation (`Auto` / `Portrait` / `Landscape`), Position (`Center` / `Top` / `Top-left`), and **Show image bounds** (red 2px canvas outline showing exact raster bounds stored in the exported PDF).
- **Export** (`export`): Opens the compact Export modal (`ActiveModal::ExportDialog`) with Scope (multi-page), Format (`PDF`, `TIFF`, `PNG`, `JPEG`), independent Output resolution (`Original` default, or `Up to 150..600 dpi` without upscaling), Color & depth (`Match page` default, `Gray 8`, `Gray 16`, `B&W 1`, `RGB 8`, `RGB 16` with compatibility matrix enforcement), and a live output summary. PDFs stream page-at-a-time through `PdfStreamWriter` with atomic staging, outward-rounded redaction re-application after downsampling, and destination overwrite protection against originals. In `Embed on sheet` mode, PDF uses the sheet `/MediaBox` while keeping the embedded `/Im0` XObject at exact cropped (and resampled) item bounds; PNG/TIFF/JPEG keep item size. In `Blend onto white` mode, the item is merged onto a white sheet buffer.

## 3. State Architecture Rules (Non-Negotiable)
All app state lives in `shinscan/app/src/page_state.rs`, `doc.rs`, and `main.rs`:
- **One source of truth per page:** Every page owns its `kind`, `opts`, `manual: BTreeSet<PageField>`, `tone`, `turns`, `crop`, `marks`, and `redactions` directly on `doc::Page`. **Never** mirror page edits into a second `SettingsPanel` or `State::tone` field, and **never** use deferred `commit()` in `poll()`.
- **Synchronous mutations:** All page and tone edits go through `page_state::edit_page()` and `page_state::edit_tone()`, which mutate the selected `Page`, enforce invariants (`black <= white - 0.02`), and immediately queue a re-render when `opts` change.
- **Stable-ID selection:** `State.selection: Selection` (`None | Preview | Page(u64)`) — never track selection by `Vec` index. Reordering, inserting, or deleting pages cannot shift selection onto the wrong page.
- **Exclusive modes via Rust enums:**
  - `CanvasTool` (`Move | Crop | Brush | Redact | Sample`) — at most one active tool.
  - `CompareMode` (`Off | Flip | Split | SideBySide`) — floating Compare bar on canvas (`\`, `Esc`).
  - `ActiveModal` (`None | TypePicker | SizeGallery | CustomSize | SavePreset | ExportDialog | ExportHidden`) — at most one modal dialog.
  - `OpenMenu` (`None | Settings | Export | Device | Purpose`) — at most one open popover/dropdown.
- **Capture vs Page isolation:** `options::schema()` holds **only** scanner acquisition and output file settings (`input.*`, `output.*`). Never add `page.*` entries to `options::schema()`.
- **Control registry:** Check [CONTROLS.md](CONTROLS.md) before adding or moving any UI control. Never duplicate a control with separate handler logic.

## 4. UI & Rune Strategy (Zero-Fork Policy)
- Use **stock upstream `rune` + `rune-kit` (`Kit::from_palette`, `Switch`, `Slider`, `Button`, `Select`, `Dialog`, `Popover`)**. Do not reimplement widgets from scratch or maintain custom `rune-kit` fork patches.
- **Weekly Rune upgrade workflow:**
  ```powershell
  cd third_party/rune
  git fetch --depth 1 origin dev
  git checkout -B shinscan FETCH_HEAD
  # Check third_party/rune/Cargo.toml for any [patch.crates-io] overrides to sync into shinscan/Cargo.toml (none as of 5829e585e)
  cd ../../shinscan
  cargo test --release -j 6 -p shinscan -p shinscan-image -- --test-threads=3
  ```

## 5. Verification Gates
Run from `shinscan/`:
```powershell
cargo build --release -j 6
cargo test --release -j 6 -p shinscan -p shinscan-image -- --test-threads=3
pwsh -File tools/ui-page-state.ps1
pwsh -File tools/ui-test.ps1 -Size 1100x720 -Out "$env:TEMP/ShinScan-dark"
pwsh -File tools/ui-resize-test.ps1
```
