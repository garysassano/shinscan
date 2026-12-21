# ShinScan · Scan quality and export plan

Proposal for ShinScan after the [upstream Rune update](https://github.com/anomalyco/rune/commit/f10c0374c26aa45871e176c2a4971c1cf9f95ff6). The original measurements used ShinScan `edc8b11` with Rune `fd70f132`. See [SPEC](SPEC.md) and [CONTROLS](CONTROLS.md) for existing behavior. The remaining items below build on Steps 1–3.

## Recommendation

**Design for scanners across manufacturers.** Use the capabilities of the selected scanner, source and driver to decide what ShinScan can acquire. Give every backend the same editing and export pipeline. Keep capture resolution and export resolution independent, including for mixed batches from different scanners.

Use **ShinScan** for the product and **`shinscan`** for the GitHub repository, checkout, Cargo workspace, executable and crate prefix. Local `main` tracks `origin/main` at `garysassano/shinscan`. Keep `shin-bucket-deployment` independent. The Cargo workspace remains in the `shinscan/` subdirectory.

**Ship independent output resolution first.** Keep full-color capture where available. Make 600 → 300 dpi an easy choice for fine documents, keep direct 300 dpi for fast batches, and always allow re-export from the original. Add real single-channel grayscale and packed black-and-white files. Use reversible compression automatically and put decisions that can remove ink in a visible preview.

| Job | Scan | Page edit | Export |
|---|---|---|---|
| Everyday documents | 300 dpi color | Check the suggested recipe | PDF, original resolution, match page |
| Fine print or skewed forms | 600 dpi color | Inspect small lettering and decimals after deskew | PDF or PNG, up to 300 dpi, match page or Gray 8 |
| Clean black text | 600 dpi color if time allows | Check a 100% sample, especially punctuation | PDF or PNG, up to 300 dpi, B&W 1. Compare 600 dpi B&W for very small text |
| Pencil, faded receipts, shaded forms | 600 dpi color | Start with cleanup off, try Gentle, retain color when it matters | Gray 8 or color, 300 dpi. Avoid automatic thresholding |
| Photos, art or archival masters | Native optical detail and highest useful source depth | Disable document whitening. Keep the untouched original | Original resolution, PNG or TIFF, RGB 16 or Gray 16 as appropriate |

These are suggested combinations of separate capture and export settings. Leave the default export at **Original resolution · Match page** so an upgrade cannot silently reduce a user's files. A preset for 600 dpi should be offered only when the chosen source can provide it.

At 600 dpi the scanner samples each axis twice as densely. A 300 dpi output pixel covers roughly four input pixels. If the scanner resolves that detail, working on the finer grid can help with deskew and jagged edges. Averaging four independent, equally noisy samples halves the standard deviation of that noise. Real scanners can have correlated noise, built-in sharpening or interpolation, and some already downsample well at 300 dpi. That makes the benefit device-dependent. The reduced image contains about a quarter as many pixels as the 600 dpi original. Compressed file sizes depend on the content.

### Scanner compatibility

- Check valid combinations of resolution, color mode, depth and transfer format separately for each source and backend. Refresh them when switching between flatbed, feeder, duplex or transparency sources. Revalidate remembered settings before capture. Keep any driver workarounds isolated in the backend.
- Treat 600 → 300 dpi as an optional document preset. A flatbed might offer 600 dpi while its feeder tops out at 300. In that case offer direct 300 dpi on the feeder and keep the flatbed preference intact. If a selected setting becomes unavailable, show the alternatives before scanning. Never silently substitute a different mode.
- Support other ratios such as 400 → 300 and 1,200 → 600 dpi. Use the delivered resolution for export geometry. Distinguish reported resolution from verified optical detail. Preserve uncertainty when the driver cannot establish it. A 16-bit export can retain intermediate tones from editing 8-bit data, but cannot recover missing sensor precision.
- Keep [historical device measurements](DESIGN.md) scoped to the tested configuration. A quality advantage on one scanner, source or driver does not establish a universal default.

### Minimally processed capture

Aim to acquire the least processed, highest fidelity samples the device can deliver. Preserve them as the original and do edits in ShinScan. Keep essential calibration, shading and defective-pixel correction unless there is a tested replacement. Prefer a verified lossless transfer and useful native precision. Request neutral settings for optional sharpening, automatic levels, whitening, noise removal, deskew, cropping and interpolation where exposed. Preserve the color profile, transfer function and extra channels where available. Avoid applying the same correction twice.

- Record what ShinScan requested, what the backend confirmed, and what remains unknown, including firmware processing. Keep the original file bytes, decoded pixel samples and sensor RAW distinct in the UI and metadata. Reserve the sensor RAW label for verified access. An unedited page, a 16-bit container or a driverless connection alone cannot establish that.
- Compare the existing eSCL, WIA and TWAIN routes per source. Prefer fidelity and reliable acquisition over any fixed route order. A direct protocol can avoid a manufacturer's desktop driver while the device still processes the image. Evaluate [WIA RAW transfers](https://learn.microsoft.com/en-us/windows-hardware/drivers/image/raw-format-data-transfer), IPP-over-USB and independent device backends as separate compatibility work. Preserve working driver routes when they provide better results or the only supported path.
- Derive each export from the original plus the edit recipe. Combine geometric operations into one final resampling pass where practical, with redaction applied before any filter can spread hidden content. Compare direct capture at the target DPI against higher-resolution capture reduced once in ShinScan. Include devices that resample internally and devices with unavoidable JPEG transfer. Check for halos, clipped tones, softened detail and lost faint marks.

## How to choose between implementations

Rank alternatives for acquisition, editing, storage and export in this order.

1. Image quality and data integrity
2. Reliability and correctness
3. Memory efficiency
4. Lossless storage efficiency
5. Compatibility and maintainability
6. Processing speed

Treat a few milliseconds per page as a tie when users would experience the same result. Prefer the solution that preserves more detail, uses less peak memory or produces smaller lossless files. For example, keep checking faint strokes and halos before choosing a resampler, even if one candidate finishes first.

Measure speed across the actual workflow. A small cost repeated per tile or frame can make panning lag, and a slow writer can stall the feeder. Give speed more weight when measurements show a meaningful effect on responsiveness, scanner throughput or total batch time. Preserve original samples and verify correct output in every case.

## Rune integration and follow-up

The workspace now pins upstream Rune `f10c0374c`. Fresh clones should initialize `third_party/rune` from `anomalyco/rune`. Existing checkouts should verify the submodule URL before updating. This revision no longer supplies the previous workspace's five Cargo patches.

| Area | Decision for ShinScan | Verification |
|---|---|---|
| Rendering | Use [Rune's GPU types](../third_party/rune/crates/rune/src/lib.rs) and [Frame::prepare_ui](../third_party/rune/crates/rune-host/src/compose/paint.rs) before the custom scan and histogram draw calls. Keep runtime WGSL compilation enabled. Naga still reflects the shader bindings. | Exercise actual shader compilation, page switches, histogram updates, Split and recovery after GPU resource release. A successful shader parse alone is insufficient. |
| Memory | Keep the current [GPU memory policy](../third_party/rune/crates/rune-gpu/src/memory.rs) as the baseline. Its allocation block sizes do not limit total texture memory. Keep the byte budget, smaller overviews and viewport tiles in step 2. | Measure the current page and comparison textures, upload staging and retained UI resources together, including after closing a large binder. |
| Preview and export | Trial [Rune's area reducer](../third_party/rune/crates/rune-image/src/mips/area.rs) for existing sRGB RGBA8 previews. It caps destination dimensions at 8,192 per axis and RGBA8 output at 256 MiB. Keep the high-precision strip resampler and density-aware grayscale and RGB writers for export. | Compare preview and export crops at 1:1. Exercise 16-bit tones and long pages without narrowing the original to fit a preview API. |
| Compression | Compare [rune-zstd](../third_party/rune/crates/rune-zstd/src/lib.rs) with the measured Zstandard implementation for tiles, and [rune-deflate](../third_party/rune/crates/rune-deflate/src/lib.rs) with zlib-rs for PDF. These comparisons are pending. | Reuse the fixtures, apply decode limits and check byte equality with an independent decoder. Measure peak memory, saved bytes and end-to-end time before changing codecs. |
| Preferences | Keep the existing JSON object under `state` through Rune's [typed preference conversions](../third_party/rune/crates/rune-core/src/prefs/value.rs). Add new export fields with defaults. | Verify files from older releases, non-ASCII names, per-device capture labels and both tooling and distribution builds. |

Repeat application memory and GUI measurements at this pin before treating historical results as release targets. The isolated codec benchmarks do not measure Rune's renderer. A framework update cannot establish scanner fidelity.

## What the optimization review changes

Read the [measured comparison and implementation priorities](OPTIMIZATION-REVIEW.md) for the current Rust libraries, results and [repeatable benchmark](benchmarks/run-review.ps1). The first memory work should include original saving and filter scratch alongside PDF streaming. A row-based PNG prototype reduced peak working set from 570 to 271 MiB on the same 600 dpi fixture. Descreen alone reached 1,599 MiB. For 1-bit PDF images, lossless generic JBIG2 produced the smallest verified payloads on all three feeder pages. Keep packed Flate and Group 4 available for compatibility.

The [second round of experiments](STORAGE-EXPERIMENTS.md) moves bounded acquisition ahead of cache tuning. Process each completed page promptly and release its full decode once the original is safe to reload. Use strips when the backend allows it. Compare a small decoded tile cache with reading the original directly before adding another file. Keep lossless PNG and TIFF as the initial master candidates. Test 16-bit byte shuffling for disposable tiles.

## Originals and storage

**Current behavior.** [Keep the original scan](../shinscan/app/src/options.rs) defaults to on and can be disabled. [Completed scans](../shinscan/app/src/main.rs) queue a save for each captured page before blank-page filtering. Previews bypass it. Imported files are referenced at their existing paths. The original and the export dialog use the same configured folder, initially `%USERPROFILE%\Pictures\ShinScan`, with `SHINSCAN_FOLDER` as an override. The dialog can save exports elsewhere. There is no originals-only folder today.

[write_original](../shinscan/app/src/jobs.rs) writes `scan0001-original.png` when the request was at most 8 bits per sample and all RGB samples are exact multiples of 257. Otherwise it writes an uncompressed RGB16 TIFF. This preserves current decoded RGB values before the edits. It does not preserve the scanner's original file bytes, all metadata, an extra channel or a sensor RAW stream. In particular, converting a scanner-supplied JPEG to PNG cannot undo JPEG loss. The saved TIFF is expensive for both grayscale and color. The PNG path also allocates full RGB16 and RGB8 intermediates.

**Proposed layout.** Keep the existing export location to respect saved preferences. Add an independently configurable **Originals folder** under Settings → Files, defaulting to an `Originals` subdirectory of the configured folder. Show resolved paths, Reveal originals, total bytes and queued/verified/failed status. A new session could look like this.

```text
Pictures/ShinScan/
  Originals/2026/12/21/<session-id>/
    scan0001-original.png
    scan0002-original.tif
    captures.json
  invoice.pdf
```

- Write one immutable master per capture, referenced by durable ID. A split scan, duplicate or re-export must reuse it. Keep edit recipes and thumbnails separate. Use the existing filename pattern plus atomic name reservation across concurrent runs. Keep the export counter independent of walking the archive. Existing files stay in place. Offer explicit relinking for a moved library.
- Capture the user's save policy when scanning starts. Create the session only for kept scans. Keep originals free of resizing, thresholding, denoising, tone edits and redaction. Select PNG 8 or 16 and TIFF with lossless compression using actual source depth, channels, transfer function and tested reader support. For confirmed native gray use a single channel. Carry channel and color metadata required for exact reopening. Preserve a fourth plane separately if infrared support arrives. Never infer low source depth solely from dark or flat content.
- When a backend supplies a complete standalone PNG or JPEG, consider retaining that original byte stream directly if it is valid, actually belongs to the scan, and reproduces the intended pixels and orientation. Mark lossy acquisition explicitly. Distinguish this opt-in byte-preserving mode from the default decoded master. Avoid saving both copies routinely.
- Save temporary files beside the master. Finalize the encoder, check flush and sync errors, atomically publish without replacement and update a recoverable session index. Verify by row-wise decoding before evicting the sole in-memory copy. Record dimensions, actual DPI and its provenance, depth, color encoding, capture ID and an integrity checksum. If a save fails, retain the recoverable page, offer Retry or Save elsewhere, and wait for pending writes on exit. Never claim a skipped feeder page was saved until that succeeds.
- Warn that originals contain unredacted information and may be inside a synced Pictures folder. Keep them out of export selections and sharing bundles. Deleting a binder page leaves masters intact. Give cache files a separate, bounded location under local application data. Honor Keep originals off, clear transient files on exit and recover or clean up abandoned staging files after a crash. Never purge masters to meet a cache limit.

**Acceptance** — A 600 dpi capture must reopen at the same physical size, with a matching decoded sample stream and source interpretation after an application restart. Test a genuine low-byte ramp, grayscale, mixed-color pages, renamed folders, duplicate sessions, canceled writes, full drives and Keep originals off. Test export at 300 and 1-bit without changing a single original sample.

## What actually costs space

The current PDF writer compresses its pixel stream with Flate. PNG also compresses repeated values. A flat field of 255 is already inexpensive, as is a uniform field of 252. Variations between neighboring pixels and between RGB channels are expensive. Cleanup changes the pixels, so a file can use lossless compression and still lose pale marks during processing.

I measured the current [image writers](../shinscan/crates/shinscan-image/src/io.rs) on the same synthetic A4 chart at 2,480 × 3,508 pixels. Each version had a 3-pixel-high gray line at level 245. Sizes include file headers and use decimal bytes.

| Input to the writers | PDF bytes | PNG bytes | Line pixels below white out of 3,000 |
|---|---:|---:|---:|
| Original chart, white background | 111,581 | 52,269 | 3,000 |
| Simulated paper noise, color | 6,332,872 | 7,803,022 | 3,000 |
| Same noise, grayscale | 2,069,730 | 2,434,357 | 3,000 |
| Gentle, color | 190,964 | 133,497 | 3,000 |
| Gentle, grayscale | 57,634 | 40,784 | 3,000 |
| Normal, color | 169,688 | 90,851 | 0 |
| Normal, grayscale | 55,499 | 36,245 | 0 |

**Gentle grayscale saved almost as much as Normal grayscale.** The extra 2,135 bytes saved in the PDF by Normal came at the cost of the entire test line. Even Gentle lightened it to about 251 in grayscale. Counting nonwhite pixels alone cannot establish readability. The grayscale examples also discard the chart's colors. The experiment isolates file size and line preservation. Real scanner optics and typical savings still need separate testing.

<details>
<summary>How to reproduce the measurements in shinscan-target</summary>

Use [render](../shinscan/crates/shinscan-target/src/render.rs) on `layout()` at 300 dpi, scale (1, 1), no offset or rotation, lid 1.0, dimensions as above. This renderer draws shapes only. Fill x = 700..1700 and y = 3290..3293 (exclusive ends) with `[245 * 257; 3]`. Keep that version as the white reference.

For every exactly white pixel in row order, replace each of its three channels independently. Start with `s = 42u32`. For each channel advance `s = s.wrapping_mul(1664525).wrapping_add(1013904223)` and write `(250 + ((s >> 16) % 5) as u16) * 257`. Leave all other pixels alone. Make separate copies of the noisy image for `clean_document_at(image, false, strength)`. For the grayscale variants apply the same weights as `jobs::fix_item` after cleanup, using widened integer math, `(54R + 183G + 19B + 128) / 256`.

Strip the fourth channel and call `save_pdf` and `save_png8_dpi` at 300 dpi directly. No other page edits or tone changes. Count line pixels whose first channel rounds below 255. This deliberately isolates paper noise, cleanup and encoding. Repeat with actual printed text before setting product defaults.

</details>

## Controls and behavior

1. **Scan** owns source, capture DPI and device bits per sample. Rename Resolution to Scan resolution. Keep capture presets restricted to `input.*`. When available, show the delivered mode and resolution beside the captured page. Changing the scanner must leave existing pages alone.
2. **Clean up** remains the home for per-page Color or Grayscale, paper cleanup and strength. Show a before/after detail for faint marks. Check the existing automatic Normal and Strong choices, especially for Faded and receipts. Keep manual overrides when the detected type changes.
3. **Page layout** continues to own physical size, orientation, alignment, Embed and Blend. Do not put an output-resolution control here.
4. **Export** opens one compact dialog for the selected page or the binder. Offer format, resolution (Original or up to 150, 200, 300, 400, 600 dpi), and encoding (Match page, Gray 8, Gray 16, B&W 1, plus RGB 8/16 when supported). Describe Gray and B&W as conversions for this copy. RGB cannot restore color already removed in Clean up. Offer a shortcut back to that page edit. Keep four-level gray under Advanced if it earns its place in testing.
5. Show a live summary such as **600 → 300 dpi · 2480 × 3508 px · A4 · Gray 8**. For mixed binders show counts by effective resolution and mode. Flag pages where forced gray or B&W will remove detected color. Provide a movable 1:1 output crop using the actual export code, including neighboring pixels for filters and threshold estimation. An optional trial encode can show exact bytes for that page and a clearly labeled estimate for the binder.
6. Continue to the existing hidden-data review and native save dialog. Offer metadata opt-ins only for PDF. Use one authoritative format selector and synchronize the suggested extension and file filter. Handle a conflicting typed extension explicitly. Cancel must clear pending scope and metadata. Reuse this flow for keyboard shortcuts and selected-page exports. Give headless auto-export the same validated settings with compatible defaults.

Use a typed `ExportOptions` snapshot with format, resolution policy, encoding and compression. Persist optional defaults under `output.*` through [options.rs](../shinscan/app/src/options.rs) and [prefs.rs](../shinscan/app/src/prefs.rs). Keep destructive conversions job-specific unless deliberately saved as a preset. Never persist metadata approvals. Preserve the current legacy `bw` → grayscale mapping. Give new 1-bit export its own value. Route UI state through the existing modal enum and stable page IDs. Update SPEC and CONTROLS alongside the implementation.

## Implementation sequence

### Current implementation

- Acquisition records source facts and route-specific combinations. Display and export swap density axes on odd quarter turns, including automatic upright. Both Embed and Blend use separate horizontal and vertical measurements.
- The master writer streams PNG rows or losslessly compressed TIFF strips. Reopening TIFF reads one chunk at a time under the decoder's existing per-chunk limits. Packed 1-, 2- and 4-bit grayscale input uses row padding. The master verifier reads back every sample without allocating a second full page.
- PDF streams compressed rows to the staged file using indirect stream lengths. TIFF exports use Deflate for Gray and RGB at both depths. These operations preserve the selected samples, including faint marks. No extra whitening runs during compression.
- Resampling processes bands of up to 128 output rows with an 8 MiB target for intermediate rows plus filter overlap. The original and edited GPU previews share a 384 MiB scan texture budget. The UI keeps one pending live snapshot and the reducer queues up to two incoming strips.
- The device backend still delivers a complete feeder batch. The writer holds at most that batch and shares its pixels with the binder. This does not impose a byte limit on the binder or a single acquisition. Page-by-page device delivery, disk-backed eviction and GPU tiling remain follow-up work.

The original milestones below describe the design and acceptance criteria. Use [the spec](SPEC.md) for current behavior.

### 1. Establish trustworthy page measurements

- [doc.rs](../shinscan/app/src/doc.rs) takes page DPI from the request. Opening ordinary images passes 300 dpi and records 8-bit color even when the decoded samples have higher precision. Introduce source facts alongside the immutable original. Record requested and delivered DPI, depth, color model and where each value came from. Share these across duplicate and split pages. Keep the 16-bit working buffer independent of source precision.
- Read PNG pHYs, TIFF X/Y resolution and unit, JPEG EXIF/JFIF and BMP pixels per metre. Validate finite positive values and units, handle unequal axes explicitly, and label missing or conflicting data as assumed with a correction in the input readout. Use 300 as the fallback. Preserve [PDF import's](../shinscan/app/src/pdf.rs) separate render DPI and original page dimensions. It currently rasterizes to 8-bit RGB.
- [TWAIN](../shinscan/crates/shinscan-devices/src/twain.rs) discards the helper's reported DPI as `_dpi`. Carry that value through. Check the applied settings or decoded header for WIA and eSCL where reliable. A request alone is insufficient proof of 16-bit capture. Mark unverified values and report downgrades.
- [Capabilities](../shinscan/crates/shinscan-devices/src/lib.rs) currently collect modes, resolutions and depths independently. Check valid combinations per route before offering them. For example, RGB24 plus Grayscale16 does not imply RGB48. Guard empty depth lists on B&W-only sources, including Preview. Test eSCL JPEG-only transport, WIA's 16-bit grayscale BMP decoding gap and TWAIN's RGB-based depth probe. Keep native grayscale capture an advanced follow-up for devices where it improves precision or throughput.

**Done when** reopening a 600 dpi PNG or TIFF preserves its dimensions in millimetres, a missing tag is visibly assumed, and an unavailable 600 dpi or 16-bit combination cannot silently become a different scan.

### 2. Bound memory before expanding high-resolution batches

Use the [memory measurements and buffer changes](OPTIMIZATION-REVIEW.md#1-where-memory-goes) to size the original-save queue and filter scratch. A 4,961 × 7,016 A4 page at 600 dpi has 34.8 million pixels. One RGBA16 buffer is **266 MiB** and one developed RGB16 copy is **199 MiB**. Ten distinct originals alone can occupy 2.6 GiB. Choosing Gray 8 for the final file does not shrink the working buffers.

- [The export worker](../shinscan/app/src/jobs.rs) prepares one page at a time. [PdfStreamWriter](../shinscan/crates/shinscan-image/src/io.rs) retains object offsets, page references and approved metadata. Finish the cross-reference table only after every page succeeds.
- Share one page preparation path for PDF and individual images. Borrow the crop where possible, process strips with a small row cache, and release buffers before the next page. Keep the existing render worker's revision checks. Include progress, cancellation and write errors. Preflight every numbered destination, protect source and original paths, stage files beside their destination and publish only completed files. Report partial batch publication if a rename fails.
- This controls **extra export memory**. [Scanner results](../shinscan/crates/shinscan-devices/src/registry.rs) still return a full batch and the binder holds originals, renders and sometimes marked copies. Add a memory estimate before large scans, bounded capture queues, page delivery as each sheet completes and eviction of inactive renders. Reload an original only from a verified lossless backing file. Respect Keep originals, make temporary storage explicit and clean it up. Avoid replaying an already-fed sheet on failover.
- [gpu.rs](../shinscan/app/src/gpu.rs) checks adapter dimensions and the shared texture budget before allocation. Oversized pages use reduced previews. Keep the full source for export.

**Done when** exporting 10 pages requires roughly the same incremental pixel-buffer memory as one page. Measure peak memory above the loaded binder separately from scan-time memory. Simulate cancellation, disk full and existing numbered files. A failed PDF must leave the previous file intact.

### 3. Add real output resampling

Keep the existing source-resolution processing in [render_page](../shinscan/app/src/jobs.rs) for detection, cleanup, filters, turns and sheet placement. Snapshot `Page::image()`, final crop, tone, redaction geometry, page dimensions and [sheet placement](../shinscan/app/src/page_state.rs) together. The original-saving path bypasses all export settings.

1. Work from marked pixels so covered source data cannot enter a filter. Intersect the hand crop with the rendered raster. Apply the same tone math as [develop.rs](../shinscan/crates/shinscan-image/src/develop.rs) at high precision. Avoid a full developed copy when rows suffice.
2. Resolve each page independently. For a cap, use `min(source_dpi, cap)` on square-pixel sources. Preserve exact pixels for Original and when the cap does not reduce the page. A 150/300/600 binder capped at 300 becomes 150/300/300. Never upscale by default.
3. For an uncropped, successfully blended sheet use the exact oriented sheet size. For an item or manual crop derive its physical extent from the retained pixels and source resolution. Round once per axis using `max(1, round(mm × output_dpi / 25.4))`. An A4 sheet at 600 is 4,961 × 7,016 and at 300 is 2,480 × 3,508. Simply halving and rounding 4,961 can add a column. Preserve actual bounds when a sheet is too small. Never re-expand a hand crop.
4. Compare a separable area-weighted reference with pic-scale Lanczos3 and a version with local overshoot limits. The [synthetic 600 → 300 test](STORAGE-EXPERIMENTS.md#4-reduction-quality) found substantial aliasing with a simple 2 × 2 average. Use that shortcut only for the exact half-size reference. Test edges, odd sizes, fractional coverage and strip boundaries. Compare high-precision linear-light and display-space reductions on printed targets. Inspect halos, faint strokes and halftones before selecting a default. The current `reduce(max)` uses an integer thumbnail factor. It cannot specify exact export dimensions. Avoid additional sharpening by default.
5. Apply the requested final color conversion and quantize once. Reapply the cropped, scaled redaction mask with outward rounding before packing, so changes to tone or sampling cannot lighten a solid box. Test decoded lossless pixels and separately check JPEG boundaries. Never include a hidden original, text layer or uncropped image stream.
6. Write output density into PNG, TIFF and JPEG. For PDF pass physical image dimensions separately from the resampled pixel grid. Preserve the sheet MediaBox, item size and offsets in points. Embed stores only the item and leaves the rest of the sheet empty. Blend remains a raster sheet. Raster formats retain the current item-only behavior for Embed.

**Done when** every writer produces the expected pixel grid and physical dimensions, repeated exports from one original are independent, and the 1:1 preview agrees with the file. A DPI tag change alone fails this test.

### 4. Encode the requested samples

**Black and white takes 1 bit per pixel.** Two bits buy four shades, which can retain some smoothing on small text. Gray 8 has 256 levels and Gray 16 has 65,536. The following is the proposed first release. A dash means the app should disable that combination and explain why.

| Output | RGB 8 | RGB 16 | Gray 8 | Gray 16 | B&W 1 | Gray 2 |
|---|---|---|---|---|---|---|
| PDF | Yes | Later | Yes | Later | Yes | Trial |
| PNG | Yes | Yes | Yes | Yes | Yes | Trial |
| TIFF | Yes | Yes | Yes | Yes | Later | — |
| JPEG | Yes | — | Yes | — | — | — |

- Replace numeric writer indexes with a format enum and one compatibility table. Represent the final raster by its dimensions, density, sample layout and stride. Use a single channel for Gray 8/16. Preserve the current Match page behavior for PDF and PNG, where `compact8` safely drops identical channels after rounding. Keep TIFF's existing 16-bit default and JPEG's quality 92 and 4:4:4 for color. Use the existing JPEG encoder's Luma mode for gray. No silent fallbacks.
- The [current B&W function](../shinscan/crates/shinscan-image/src/page.rs) has a soft transition between ink and paper. It produces intermediate grays. Reuse its local paper estimator at **output DPI** and apply a hard, adjustable threshold after resizing. Avoid dithering on text. Show what disappears before accepting. Keep new B&W encoding separate from the old page recipe. Test four-level quantization against Gray 8 and B&W on the same text before exposing another choice.
- For PNG use grayscale color type 0, pack 1/2-bit samples most significant first with row padding, write 16-bit samples in network order and set pHYs. See the [PNG specification, sections 7 and 11](https://www.w3.org/TR/png-3/). For TIFF use the pinned encoder's Gray8 and Gray16 types with resolution units. Defer packed TIFF until both encoding and reopening handle row padding and polarity.
- For PDF use DeviceGray and actual BitsPerComponent, with zero black and maximum white for Flate. Start with packed 1-bit Flate in the existing PDF 1.4 writer. If archival PDF is needed later, 16-bit image samples require PDF 1.5 or later. Test independent readers and inspect decoded image streams directly because the app's PDF renderer returns 8-bit pages. See [PDF image dictionaries, Table 89](https://opensource.adobe.com/dc-acrobat-sdk-docs/standards/pdfstandards/pdf/PDF32000_2008.pdf#page=215).

**Done when** file headers, sample counts, decoded levels and polarity match the choice. Test widths 1, 7, 8, 9 and 13, a 16-bit ramp with distinct low bytes, per-channel curves, and a single colored mark on an otherwise neutral page. Keep unsupported combinations unavailable in UI and reject them in headless mode.

### 5. Optimize whitespace without losing content

| Priority | Change | Acceptance check |
|---|---|---|
| First | Use existing Embed for a receipt or card on A4. Preserve solid white runs on Blend. Offer the current Gentle cleanup with review and make it easy to disable | Receipt remains the same physical size. The faint footer stays in place. No extra automatic whitening pass |
| First | Extend the [codec tests](OPTIMIZATION-REVIEW.md#2-file-sizes-and-codec-decisions) to real scans for PNG filters, TIFF Deflate predictors and PDF Flate with and without [PNG row predictors](https://opensource.adobe.com/dc-acrobat-sdk-docs/standards/pdfstandards/pdf/PDF32000_2008.pdf#page=36) | Decode to identical samples. Log file bytes and CPU time per page. Use predictors only where they help |
| Next | For true B&W integrate packed Flate and Group 4, then test lossless generic JBIG2 in complete PDFs | Verify inverted pages, odd widths, line endings and independent PDF viewers. Keep the simpler codec if gains are small |
| Next | If paper noise remains after normal editing, add a protected background option within Clean up | Require near-neutral, locally flat paper close to the estimated background. Exclude edges, strokes, highlights, colored marks and photo regions. Preview changed pixels and allow undo |
| Later | For sparse Blend PDFs, benchmark excluding only exactly white outer rows and columns while retaining their position via the PDF transform | Keep the MediaBox and rendered pixels unchanged. Handle an all-white sheet as an empty page. Reconcile Show image bounds and PDF reimport before shipping |

Avoid a blanket rule such as “everything above 245 becomes white.” No automatic color removal based on a sampled heuristic. [Meaningful-color detection](../shinscan/app/src/identify.rs) can suggest a mode, but a tiny stamp can fall between samples. Keep lossless channel compaction exact. Avoid lossy symbol matching on text and numbers. Consider an explicit photo-oriented JPEG-in-PDF mode only after lossless measurements.

## Verification and release

- **Test across scanners.** Cover multiple manufacturers and the WIA, TWAIN and eSCL backends. Include flatbeds, document feeders, duplex devices, network scanners and photo or film sources where available. Record results by model, driver version, backend and source. Use simulated capabilities in CI for missing modes, mismatched depth and resolution, and switching between sources. Track hardware coverage separately. For sources without both 300 and 600 dpi, test available settings and confirm unavailable presets stay disabled.
- **Baseline.** At the merged Rune `f10c0374c` pin on Windows, `cargo test --release --locked --workspace -j 6 --no-fail-fast -- --test-threads=3` from `shinscan/` passed 173 tests (including Milestone 1 resampling/encoding, Windows atomic-sync writes, and GPU texture-limit fallback), `cargo check --release --locked --no-default-features -p shinscan -j 6` succeeded for the distribution feature set, and `pwsh -File shinscan/tools/preflight.ps1` passed across all six layouts, startup silhouettes, narrow Split-compare, minimum window, light theme, ExportDialog end-to-end flow, and per-page state isolation. Hardware-dependent tests return early without their opt-in environment variables, and no live hardware scan was performed for this proposal.
- **Test the quality claim.** Scan the same [printed chart and six feeder pages](print/README.md) at 300 and 600 dpi on the same route with identical settings. Repeat three times. Compare direct 300, 600 reduced to 300 and native 600. First disable cleanup, sharpening and automatic levels, then repeat with the intended document recipe. Compare at identical physical size and 100% output pixels. Record scan time, export time, peak memory, bytes, measured DPI, paper noise, edge halos, tiny text, punctuation, rules and colored stamps. Use `shinscan-target analyse FILE 300` on both 300 dpi outputs. A plain-paper print limits absolute sharpness measurements. Promote 600 → 300 only where repeated comparisons justify the extra time.
- **Protect content.** Pair each positive filter test with a preservation test. Include the synthetic faint line, a pencil note, 6 pt bottom line, decimal points, dashed rules, a pale blue footer, shaded forms, thermal print and a photograph. Verify no change to the original and no cumulative loss across repeated exports. Check that selecting a single page never includes metadata or content from other pages.
- **Check geometry and privacy.** Cover portrait and landscape, rotation, split items, hand crop, Embed offsets, Blend, No frame, mixed DPI and a too-large item. Require exact expected raster dimensions, PDF geometry within 0.01 point of its intended value and raster size within rounding tolerance. Compare two pages differing only beneath a redaction with identical edits. Their exported visible pixels must agree. Check decoded streams and metadata as well as screenshots.
- **Exercise the UI and release build.** Extend [preflight](../shinscan/tools/preflight.ps1) to cover the whole workspace, export modal, save/cancel, six layouts, narrow windows, keyboard use and preference migration. Run `pwsh -File shinscan/tools/preflight.ps1` from the repository root and inspect screenshots before shipping. Keep synthetic tests in CI and real scanner runs opt-in.

## Additional project improvements, in priority order

1. **Make blank-page removal recoverable.** [main.rs](../shinscan/app/src/main.rs) can omit faint duplex sides and report “originals kept” even when saving is disabled or has not succeeded. Hold uncertain pages for review, track actual save completion and offer Restore. Surface original-save failures until acknowledged. Show original storage separately from export size.
2. **Make the measurement tool trustworthy.** [The target CLI](../shinscan/crates/shinscan-target/src/bin/shinscan-target.rs) accepts `scan --bits 16` but its save path calls `save_png8` without density. Preserve depth and DPI, print actual transport and add a reproducible comparison command for the chart above. Avoid benchmarking 16-bit quality through an 8-bit intermediate.
3. **Improve import and session recovery.** Move ordinary image decoding off the UI thread, retain drop order across mixed image/PDF imports and handle multi-page TIFF explicitly. Add versioned project files for original references, edits, item regions, redactions and page order. Flag missing sources and keep editable originals separate from shareable exports.
4. **Clarify setup and documentation.** Document recursive submodule initialization (`.gitmodules` now points directly to upstream `anomalyco/rune`), the pinned Rune commit, `dxcompiler.dll` placement (and FXC fallback) and the optional 32-bit TWAIN helper. Update the spec's Raw description to explain automatic identification on live scans and the print guide's old Document-purpose instructions.
5. **Add searchable PDF after the export path is reliable.** Run OCR only on the final redacted page, with coordinates mapped to the same sheet transform. Make it opt-in and test that hidden source text cannot return. Keep photo color management and ICC profiles as a separate fidelity project.

**The first milestone is complete when** a single 600 dpi scan exports as a 300 dpi PDF or PNG, the copy reopens at the correct size, and the same untouched scan can still export at 600 dpi. Add Gray 8/16 and B&W 1 next, then evaluate compression improvements using the [selection priorities](#how-to-choose-between-implementations).
