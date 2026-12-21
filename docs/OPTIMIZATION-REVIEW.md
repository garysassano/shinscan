# ShinScan memory and file-size review

[Export plan](EXPORT-PLAN.md) · Code at `edc8b11` · Research and Windows benchmarks on 2026-12-21

**Start with streaming the original save, retaining fewer full-size buffers, and making the expensive filters operate on bands.** The largest measured peak was the descreen filter, even without the binder, GPU or a second original. For files, measure lossless compression separately from edits that change or discard pixels. Choose speed and exact recovery for masters, then optimize distribution copies for their purpose.

This is a focused comparison of viable implementations for a Rust desktop scanner. The benchmarks use public test pages and synthetic noise. The measured winners apply to those inputs. Hardware scans, the six-layout GUI, full application peak memory and production reader interoperability still need validation.

**Follow-up.** The [acquisition, cache and quality experiments](STORAGE-EXPERIMENTS.md) extend the single-page results below. They include multi-page memory, a simulated transfer, temporary file size, repeat visits during panning, independent JPEG XL decoding and resampling artifacts. Bound the number of decoded pages before optimizing tile codecs.

## 1. Where memory goes

The table shows Windows peak working set sampled in separate release processes, each with a single 4,961 × 7,016 RGBA16 input at 600 dpi and a deterministic pattern of colored marks. The baseline includes the input. Each row is an independent test. Adding the rows would double-count memory.

| Operation | Peak MiB | First change |
|---|---:|---|
| Input only | 270.0 | Keep inactive originals at native depth |
| Current RGB8 original conversion and save | 569.8 | Remove the full RGB16 extraction and RGB8 conversion |
| Row-streamed RGB8 prototype | 270.8 | Adopt after testing all sample layouts and failures |
| Paper cleanup | 338.9 | Keep the reduced paper grid and reuse blur scratch |
| Dust and specks | 373.0 | Replace the full component label array |
| Sharpen | 944.8 | Calculate extrema and apply corrections in bands |
| Grain reduction | 935.2 | Reuse the mean and variance planes for coefficients |
| Descreen | 1,599.1 | Shorten buffer lifetimes first, then tile the mask and blending |

**The original-save prototype saved 299 MiB at peak.** The current save path produced 124,627 bytes and the streamed writer produced 125,005 bytes. Both decoded to exactly the same RGB samples as the fixture and recorded 600 dpi density. Streaming saved memory here and added 378 file bytes. The prototype knows its input is RGB8. The shipping implementation must first establish the original depth and channel count without narrowing data. The test mirrors [write_original](../shinscan/app/src/jobs.rs) from pixel extraction onward and uses the real PNG writer. It skips discovery, naming, queues and the UI.

Working set is resident RAM. Private allocations can be higher, particularly with zero-filled pages. The speck test sampled 484 MiB of private memory. Profile both metrics, GPU memory and temporary disk independently.

### Reduce memory in this order

1. **Write rows and strips.** Use [png::StreamWriter](https://docs.rs/png/latest/png/struct.StreamWriter.html) and [TIFF strips](https://docs.rs/tiff/latest/tiff/encoder/struct.ImageEncoder.html). Preflight sample depth, equality of channels if necessary, dimensions and stride in one allocation-free pass. Have each writer request a row or strip with the correct byte order. Flush and check finalization errors. Share the output code between originals and exports, with separate pixel sources. Keep originals free of page edits.
2. **Remove redundant full-page allocations.** In [pdf.rs](../shinscan/app/src/pdf.rs), move the input bytes into Hayro and use `pdf.data().as_ref()` for inspection. Convert the rendered pixmap directly to the desired storage, avoiding the extra RGB vector. In [decode.rs](../shinscan/crates/shinscan-devices/src/decode.rs) and [load_tiff](../shinscan/crates/shinscan-image/src/lib.rs) read into bounded rows or chunks. Handle interlaced PNG separately. Guard dimensions, multiplication and total allocation before decoding. The pinned TIFF reader's default decoded buffer limit is 256 MiB. A 1,200 dpi A4 RGB16 image exceeds it. Use bounded chunk decoding instead of unlimited decoder settings.
3. **Reduce filter scratch.** At 600 dpi each full `f32` plane costs 132.8 MiB. In [filters.rs](../shinscan/crates/shinscan-image/src/filters.rs), reuse luminance after constructing positive/negative deviations. Release the gradient before blending. Reuse an existing plane for the mask and write blends straight back. The current column blur collects all bands before copying them back. Use a sliding row window with per-column sums. Start with 128 or 256 output rows per band. Include the total support radius of all consecutive passes and crop the overlap. Clamp only at the true image edge. Check against the original implementation across band boundaries, including film and halftones. Use the [libvips region model](https://github.com/libvips/libvips/wiki/Why-is-libvips-quick) as an architectural reference while keeping the implementation in Rust.
4. **Pack masks and limit connected-component state.** In [remove_specks_at](../shinscan/crates/shinscan-image/src/document.rs), the full u32 label is only checked for zero. Replace it with a packed visited mask, reducing its theoretical 600 dpi payload from 132.8 to 4.15 MiB. Also pack ink and light flags or compute them where needed. A Rust `Vec<bool>` stores a byte per element. A later scanline run-based component pass can retire completed components, retain only bounded candidate runs and use a coarse spatial index. Preserve 8-connectivity, dash patterns, punctuation and the current near-text rule. Include worst-case checkerboards and solid black regions.
5. **Keep the binder small.** The immutable capture store should retain actual RGB8, Gray8, Gray16 or RGB16 pixels or a verified master on disk. A native RGB8 A4 page is about 99.6 MiB versus 265.6 MiB in RGBA16. A native Gray8 page is about 33.2 MiB. Expand only active regions to the existing working representation. Preserve linear vs encoded data, film channels, original metadata and exact reloading. Keep the existing shared references for duplicates. In [doc::remark](../shinscan/app/src/doc.rs) reuse dirty tiles for brush work and rasterize redactions into the export input before any resampling. Evict by bytes with a least-recently-used policy. Pin unsaved data, active edits and exports.
6. **Bound acquisition.** [WIA](../shinscan/crates/shinscan-devices/src/wia.rs) holds the transfer streams until download completes. [eSCL](../shinscan/crates/shinscan-devices/src/escl.rs) reads entire responses and accumulates decoded pages. [TWAIN](../shinscan/crates/shinscan-devices/src/twain.rs) receives page-sized buffers from its helper. Send completed pages to a bounded consumer, release streams promptly and apply limits by byte count. Preserve every final page. Coalesce only replaceable live previews and stale render requests. Provide room for callbacks to finish and cancellation to drain without blocking the driver. Drain pending original writes on shutdown and record failures by capture ID.
7. **Budget the whole process.** [GPU uploads](../shinscan/app/src/gpu.rs) still create a full RGBA16 texture despite chunked transfers. Budget the current frame, comparison frame, staging, thumbnails and CPU buffers. Use a reduced overview and high-resolution viewport tiles with generation IDs. Schedule large filters and exports against a shared byte budget. Keep a virtual white sheet until pixels are requested. For the PDF writer, stream pages, store only offsets and approved metadata, and allow large jobs to cancel without publishing partial output.

Suggested first targets for the same fixture are under 32 MiB of extra working set for the streamed original writer and under 256 MiB of scratch for any one banded filter. Also compare 1, 10 and 50-page batches. Extra export scratch above the already-loaded binder should remain within one page's working budget. These are engineering targets to verify.

## 2. File sizes and codec decisions

### Lossless masters

I rendered page 1 of the [feeder test](print/README.md) at 300 dpi. I added independent 250–254 noise to exactly white RGB samples, then created a separate 16-bit stress case by adding pseudorandom low bytes. This deliberately makes compression difficult. It does not simulate the response of any particular scanner. All tested lossless image writers passed a full decoded-sample comparison. Only compare within the same depth.

| RGB output | Default backend, bytes | zlib-rs build, bytes |
|---|---:|---:|
| PNG 8 default | 11,380,584 | 11,450,705 |
| PNG 8 unfiltered | 8,911,728 | 8,823,590 |
| PNG 8 minimum entropy | 11,032,067 | 11,119,726 |
| TIFF 16 uncompressed | 52,199,682 | 52,199,682 |
| TIFF 16 Deflate | 41,137,893 | 40,736,101 |
| TIFF 16 Deflate with horizontal predictor | 43,001,282 | 42,603,859 |
| TIFF 16 LZW with horizontal predictor | 54,964,811 | 54,964,811 |
| PNG 16 default | 42,649,175 | 42,172,881 |
| PNG 16 unfiltered | 41,135,655 | 40,735,340 |

**Keep PNG for 8-bit originals.** Unfiltered here means skipping the reversible row transformation, with DEFLATE still enabled. It reduced bytes by 21.7% on the default backend. Test a few representative strips, reset the predictor at the strip boundary for the trial, include the preceding row where needed and choose between adaptive and unfiltered. Keep the existing default when the sample is inconclusive. Confirm the result using the streaming API because this size comparison used whole-image encoding.

**Add Deflate to 16-bit TIFF and keep PNG16 available.** Plain Deflate saved 21.2% on this fixture. Horizontal prediction increased the file size. LZW with prediction even exceeded the uncompressed size. Compare both predictors on smooth gradients and continuous-tone photographs before choosing defaults. PNG16 and TIFF Deflate were almost tied here. Prefer TIFF for strip access and PNG16 for a portable single image when verified by external readers. Never throw away noisy low bits in a master.

**Test the backend switch independently.** [flate2](https://docs.rs/flate2/latest/flate2/) 1.1.11 uses miniz_oxide in the app today. The dependency tree already includes zlib-rs 0.6.9 through Hayro. Enabling the zlib-rs feature in the isolated build cut the noisy default RGB8 PNG encode from 1,986 to 334 ms while slightly increasing size. For unfiltered PNG it went from 1,994 to 658 ms. These are individual in-memory timings. Pin and inspect feature selection with `cargo tree -e features -i flate2` because other crates can activate competing defaults. Check read compatibility, CPU time, memory, final binary and all app tests before adopting.

### Monochrome PDF and PNG

I compared compressed image payloads on pages 1, 3 and 6, including the almost blank sheet and small type. The numbers exclude PDF object overhead. The three 1-bit variants all received the same thresholded mask. The fixed threshold of 128 isolates the codecs. Use the reviewed thresholding workflow for faded paper.

| Page | Gray 8 Flate | Gray 8 Up + Flate | Packed 1 Flate | Group 4 | Lossless JBIG2 |
|---|---:|---:|---:|---:|---:|
| 1 · body text | 288,751 | 332,246 | 65,198 | 35,299 | 23,330 |
| 3 · bottom line | 12,137 | 20,539 | 1,987 | 1,016 | 596 |
| 6 · fine print | 313,381 | 365,649 | 67,144 | 40,755 | 25,451 |
| **Total bytes** | **614,269** | **718,434** | **134,329** | **77,070** | **49,377** |

- **Grayscale.** Keep plain Flate as a candidate. The fixed PNG Up predictor lost on all three pages. Also test adaptive PDF predictors on different data. For exact gray or indexed rasters consider packing fewer bits only when expanding the samples or palette reproduces every requested value and the mode permits it. Preserve explicitly requested Gray 8 and Gray 16.
- **Black and white.** Ship packed Flate as the reference and [CCITT Group 4](https://github.com/pdf-rs/fax) as a compact option. Its payload was 42.6% smaller than packed Flate. The test used `fax` 0.2.7 already present through TIFF. Check width limits, bit polarity, row padding, end markers, PDF `/K -1`, dimensions and interoperability using multiple readers. PNG uses its own packed grayscale and Deflate.
- **Smallest tested 1-bit payload.** [jbig2enc-rust](https://docs.rs/jbig2enc-rust/latest/jbig2enc_rust/) 0.6.4 in generic-region Lossless mode saved 63.2% over packed Flate and 35.9% over Group 4. A separate [hayro-jbig2](https://docs.rs/hayro-jbig2/latest/hayro_jbig2/) decoder recovered every binary pixel. These checks cover the embedded streams. An integrated PDF still needs testing. Gate this option on full PDF reader tests, encode limits and dependency cost. Keep symbol matching and substitution off. [OCRmyPDF documents the substitution risk](https://ocrmypdf.readthedocs.io/en/stable/installation.html). The initial reduction from gray to one bit is still lossy.
- **Thresholding.** Compare the existing local background estimator with [Sauvola](https://www.sciencedirect.com/science/article/pii/S0031320399000552) for uneven illumination. Calculate local mean and variance with rolling sums and squared sums using adequate precision. Avoid two page-sized 64-bit integral arrays. Use a physical window size, compare punctuation, strokes and OCR character error on known text, and keep grayscale when detail is uncertain.
- **Whitespace and mixed pages.** Preserve exact white margins via PDF placement, omit truly empty image regions and reuse identical final raster objects only after verifying identical bytes and interpretation. Count object overhead before tiling. For one colored stamp on neutral text, first compare an exact indexed palette or a small RGB region with an otherwise gray raster. Reconstruct the decoded result pixel for pixel. Treat [mixed raster content](https://www.leadtools.com/help/leadtools/v15/mrc/clib/dllsteps/generalinformation.htm) with a high-resolution ink mask and a lower-resolution background as a separate optional delivery mode. It can discard detail. Apply redactions before segmentation and to every resulting layer. Do not retain hidden imagery behind masks.

### JPEG copies

The existing [jpeg-encoder](https://docs.rs/jpeg-encoder/latest/jpeg_encoder/struct.Encoder.html) 0.6.1 produced 1,334,009 bytes at quality 92 and 4:4:4. Optimized Huffman tables produced 1,186,691 bytes, an 11.0% saving. Both JPEGs decoded identically to each other. JPEG remains lossy relative to the source. The optimized encode took 98 versus 76 ms. Measure its extra buffering before enabling it for large images. Use Luma for grayscale. Test direct row input via ImageBuffer. Use this only for exports, never as a recompression step for masters.

## 3. Resizing and library shortlist

These timings cover a single 16-bit grayscale plane, one warm-up and the median of five single-threaded runs, with a preallocated destination. They omit tone conversion, decoding and encoding. The 4,960-wide input is exactly divisible. The 4,961-wide input models A4 at 600 dpi. Both are 7,016 pixels tall and target 2,480 × 3,508. Peak working set includes input and output.

| Tested implementation | Even width | A4 width | A4 peak MiB |
|---|---:|---:|---:|
| Integer 2 × 2 average | 2.57 ms | Inapplicable | — |
| [pic-scale](https://github.com/awxkee/pic-scale) 0.7.17 Lanczos3 | 13.62 ms | 14.18 ms | 88.0 |
| [fast_image_resize](https://github.com/Cykooz/fast_image_resize) 6.2.0 Lanczos3 | 29.05 ms | 28.48 ms | 121.6 |

**Prefer pic-scale for the next quality trial.** Hayro already pulls in 0.7.16. Benchmark the exact pinned version or deliberately unify the patch update. Keep a streaming area resampler as the bounded-memory reference. Compare fractional area coverage, Lanczos3 and softer kernels on type, diagonals, ink spread, pale handwriting, photographs and halftones. Compare display space and linear light. The probe checks a uniform sample only. Faster processing does not prove better edges. Always map from the full-page coordinate system to avoid tile seams.

### Additional candidates checked online

Versions reflect the registry search during this review. Some documentation indexes lag the registry. Only the versions in the measurements above were run for those results.

| Area | Candidate | Decision |
|---|---|---|
| Core file writers | [png](https://docs.rs/png/latest/png/struct.Writer.html) 0.18.1, [tiff](https://github.com/image-rs/image-tiff) 0.11.3, [jpeg-encoder](https://docs.rs/crate/jpeg-encoder/latest) 0.7.1 | Existing pins already support the first optimizations. Test upgrades separately from algorithm changes. Check strip, density, color and malformed-input cases |
| DEFLATE | [zlib-rs](https://github.com/trifectatechfoundation/zlib-rs) 0.6.10 | Compare the patch update after the measured 0.6.9 build. Keep the pure Rust path |
| Extra PNG compression | [oxipng](https://github.com/oxipng/oxipng) 10.2.1, optional Zopfli | Trial as a separate slow archival optimization. Check native libdeflater dependency, CPU and peak memory. Keep pHYs, color metadata and explicit precision. Retain the old file until the new one verifies smaller and identical |
| Bilevel | [fax](https://docs.rs/crate/fax/latest) 0.3.0, [ccitt](https://docs.rs/ccitt/latest/ccitt/) 0.1.0 | Compare direct packed row support and independent decoding to the tested 0.2.7. Avoid adding two implementations to the shipping binary |
| Preview decoding | [zune-jpeg](https://docs.rs/zune-jpeg/latest/zune_jpeg/) 0.5.17 | Test reduced-resolution JPEG previews and decode-into buffers. Retain original source and full fidelity for export. Test CMYK, orientation and unusual sample depths |
| Temporary tiles | [lz4_flex](https://docs.rs/lz4_flex/latest/lz4_flex/) 0.14.2, [zstd-native](https://docs.rs/zstd-native/latest/zstd_native/) 0.2.2 | The follow-up tested the pure Rust Zstandard implementation. Compare raw and Zstandard level 1 tiles against direct master reads in the app. Avoid a second permanent copy |
| Other master formats | [JPEG XL lossless](https://docs.rs/jxl-encoder/latest/jxl_encoder/) and [JPEG-LS via CharLS](https://github.com/team-charls/charls/blob/main/README.md) | Research only. Test compression and read time against PNG16 and TIFF, viewer support and exact color/metadata preservation. CharLS brings C++. The [jxl-encoder](https://crates.io/crates/jxl-encoder/0.4.0) package lists AGPL or commercial licensing |
| Smaller photo copies | [zenjpeg](https://github.com/imazen/zenjpeg) 0.9.1 | Evaluate only with a distribution license decision and a photo corpus. Prefer the already-measured Huffman optimization first |

Keep application download size separate from document size. Measure the Windows distribution build with and without each candidate and its feature flags. [Cargo.toml](../shinscan/Cargo.toml) already defines a stripped LTO distribution profile. Compare the app with dev tools disabled, inspect duplicate versions via `cargo tree -d`, include helper executables and required DLLs and rerun startup tests. The earlier [Rune size study](rune-gaps/G2-exe-size.md) used a prototype. Repeat it on the shipping app.

## 4. Repeat the checks

From the repository root in PowerShell 7 on Windows with the Rust toolchain installed, run the [driver](benchmarks/run-review.ps1). It builds the [probe](benchmarks/scan-review.rs) under the ignored `shinscan/target` directory and does not change application dependencies. The first run may download crates. Add `-Offline` when they are cached.

```powershell
pwsh -NoProfile -File docs/benchmarks/run-review.ps1
```

- Reference machine was a Windows x64 Ryzen 7 9800X3D, Rust 1.100.1, release profile, three Rayon threads. Each memory mode starts a separate process. The driver polls peak working set and private bytes approximately every 4 ms. Brief private-memory peaks can be missed. Windows and allocator behavior will vary.
- The package seeds its independent lockfile from ShinScan and pins direct benchmark dependencies. Preserve its resolved lockfile when comparing machines. The two builds differ by the flate2 zlib-rs feature. Timings are directional. Codec byte counts are deterministic for the tested versions. Measurements include a complete file for PNG, TIFF and JPEG, and only the image stream for PDF codecs.
- Before changing defaults, test actual optical 300 and 600 dpi samples on glass and feeder. Add smooth 16-bit gradients, photos, genuine scanner noise, tiny color annotations, blank sheets, faded paper and odd-width bitmaps. Publish median and tail latency, original and exported bytes, peak CPU and GPU memory, temporary disk use, output equality and failure recovery. Block lossless changes on any sample mismatch. Report lossy quality separately.
