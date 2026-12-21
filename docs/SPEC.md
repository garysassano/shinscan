# ShinScan — Current Spec & Architecture

Single source of truth for **what ShinScan is today**. Historical research, spikes, and superseded UI iterations live in [DESIGN.md](DESIGN.md).

## 1. Core Product Principles
- **Full-Rust native desktop app** on **pure upstream Rune** (`third_party/rune`, zero fork patches).
- **Non-destructive by construction with bounded residency:** Every acquired scan or opened file is stored in a shared `CaptureRecord` keyed by stable `capture_id`, retaining compact native samples (`Gray8`, `Gray16`, `Rgb8`, `Rgb16`, or `Rgba16`) paired with `SourceFacts` (effective DPI + provenance, native bit depth, color model, and route), a lightweight overview, and explicit backing state. Adjustments live in a per-page recipe; duplicates and split items share one capture record. Separate CPU, GPU, and scratch-disk byte budgets track allocations once per shared owner. Kept originals go into a dedicated session under the configured Originals folder; before publication ShinScan reopens the staged PNG or TIFF, compares dimensions, channel layout, precision, density and samples against the capture, and records the file CRC32 in `captures.json`. A damaged index blocks further original saves to that session and stays intact. Inactive renders, marked copies, and verified captures evict in LRU order and reload on a single serialized background worker with CRC32 verification and generation checks. Failed saves stay pinned and expose **Retry** and **Save elsewhere** recovery controls.
- **Incremental delivery & bounded pipeline:** Multi-page scans stream completed pages one at a time through `Scanner::scan_incremental` into the binder and sequential verified-original writer with backpressure and cancel-responsive polling; device failover is forbidden once paper may have moved or any page was accepted. Decoding, filters (`descreen`, `guided`, `sharpen`), bit-packed scanline-run speck detection, incremental brush marks, and streaming band export (crop view -> band develop -> rolling resampler -> outward redactions -> encoder) run in bounded scratch memory. Oversized or small-adapter GPU previews keep a box-reduced overview for Fit and restore exact 1:1 full detail when zoomed to `>= 1:1` via a byte-limited LRU tile cache (`TileCache`, 512 px tiles with 1-tile pan border) strictly within the 384 MiB GPU scan texture budget.
- **Lossless compression & delivery formats:** `flate2` uses the `zlib-rs` backend. 8-bit PNG uses strip-sampled filter selection (`Adaptive` vs `NoFilter` vs `Sub`), Deflate TIFF uses strip-sampled horizontal differencing (`Predictor = 2` vs `1`), PDF Flate uses sampled PNG Up row predictors (`/Predictor 12`), B&W 1-bit PDF uses CCITT Group 4 (`fax`) with automatic Flate fallback, sparse Blend PDFs omit exact-white outer margins via the PDF `cm` transform (with all-white pages using a white fill rect and no image XObject), and delivery JPEG uses direct row input with optimized Huffman tables (bit-identical decoded pixels at quality 92, 4:4:4).
- **Pending saves & shutdown:** A new scan waits for the previous batch's original writer to finish on a worker thread. Closing normally waits for acquisition, original saves and exports, and cleans only owned transient session-cache files. A failed save keeps the app open to display the error. Pressing `Escape` during an active export cancels cleanly between bands without clobbering existing files.
- **Export destinations** are checked against the entire binder, skipped blanks and verified originals. Only a matching single file selected through the native save dialog can be replaced. All numbered files are staged before publication. A late filesystem failure reports how many files were published.
- **Scan first, identify & adjust afterward:** Opened files start as `Kind::Raw` (`opts: None`) in the **Identify** workspace, while live non-film scanner captures auto-identify once on their first render (reversible via any manual type choice). Scanner capture settings never mutate existing pages.

## 2. Workspaces (Top Bar, Left to Right)
1. **Scan** (`ws-scan`): Scanner picker, source, Scan resolution, bit depth (filtered to valid per-profile `(mode, bit_depth, resolution)` combinations), feeder options, capture presets, and Scan / Preview / Open actions (always captures Color when supported so every page keeps its full RGB original).
2. **Identify** (`ws-identify`): Document type gallery (sets size priors and suggested defaults while preserving manual overrides) and multi-item flatbed splitting ("One item" vs "Several"). ID-1 cards (bank, ID, driving and health cards: 85.60 × 53.98 mm, 3.18 mm corners, ISO/IEC 7810) are recognized on the glass at any angle (`shinscan-image/src/cards.rs`): the known size is fitted to all four edges at once, so shadows are not taken for the card. A lone card becomes type `ID or bank card` by itself; a card-sized box on a printed page does not. The cut has the exact standard size, white outside the round corners, and is turned upright from known card words, dates, the chip and the magnetic stripe (`app/src/ocr.rs`, Windows' own offline text recognition; text is counted, never stored). Without clear evidence a card stays as it lies. Several cards with nothing else on the glass each become a page by themselves (`multi::split_cards`; **Undo split** brings the scan back as one page). Two items of one size can share a sheet at real size, one above the other in the middle (`app/src/sides.rs`): **Scan other side** scans the back of a card and joins it to its front, **Put pages … on one sheet** joins neighbors. Pages are never joined unasked. The items stay separate pages inside the joined page (`Page.sides`), so each can be turned, swapped or given its own page again.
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
- **Fixed frame:** switching between the three inspector styles (`List`, `Tabs`, `Icon bar`) never moves the canvas or panels vertically. All three take the top bar height from `layouts::HEADER_H`, and preflight compares them. The scanner controls are always in the top bar; there is no sidebar option.
- Use **stock upstream `rune` + `rune-kit` (`Kit::from_palette`, `Switch`, `Slider`, `Button`, `Select`, `Dialog`, `Popover`)**. Do not reimplement widgets from scratch or maintain custom `rune-kit` fork patches.
- **Desktop integration (`desktop.rs`):** `desktop::sync` follows `State.busy` once per poll: scanning and exporting keep the display on and show a busy bar on the taskbar button, waiting for paper shows it as paused, and finishing flashes the button when another window is in front. On a low-memory warning from Windows, pages that can be reloaded from disk are dropped down to half the CPU budget. A copied page goes through the export pipeline (crop, tone, cleanup, redactions) and is reduced to 11 megapixels only when larger.
- **Weekly Rune upgrade workflow:**
  ```powershell
  cd third_party/rune
  git fetch --depth 1 origin dev
  git checkout -B shinscan FETCH_HEAD
  # Check third_party/rune/Cargo.toml for any [patch.crates-io] overrides to sync into shinscan/Cargo.toml (none as of ebcbdc9dd)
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
