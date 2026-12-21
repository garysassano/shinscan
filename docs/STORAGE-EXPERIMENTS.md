# ShinScan acquisition, storage and image quality experiments

[Export plan](EXPORT-PLAN.md) · [First review](OPTIMIZATION-REVIEW.md) · Windows, 2026-12-21 · App revision `edc8b11`

**First, release completed pages promptly.** Moving from ten retained full decodes to one at a time reduced the median peak working set by 81% in the test below. Even retaining all ten at RGB8 took about a gigabyte. Changing the lifetime of a page matters more than choosing the fastest compressor.

These are isolated Rust prototypes with synthetic inputs. They exercise the real BMP decoder in two paths and the real original PNG writer in one. No production code, scanner settings or defaults changed. The [raw log](benchmarks/storage-results.txt) contains all three trials.

## 1. Acquisition and saving

Each page was a fresh read of the same 4,961 × 7,016, 600 dpi, bottom-up 24-bit BMP. It has row padding, distinct colored corners, dark bars and near-white lines. No deduplication. Times begin after fixture creation and end after the last PNG closes. They exclude the separate verification pass. Each output was reopened and compared against the generated RGB values for **every pixel**, plus dimensions, depth and both density fields.

| Path | Pages | Peak working MiB | Sampled private MiB | First save ms | All saves ms |
|---|---:|---:|---:|---:|---:|
| Retained RGBA16, current conversion | 1 | 569.9 | 566.8 | 205 | 210 |
| Retained RGBA16, current conversion | 10 | 2,959.9 | 2,961.8 | 1,462 | 2,210 |
| Retained native RGB8, row writer | 10 | 1,001.2 | 999.2 | 282 | 488 |
| One full decode at a time, strip writer | 10 | 569.3 | 566.8 | 190 | 1,860 |
| Seekable source, synchronous handoff | 10 | 8.2 | 4.3 | 26 | 252 |
| Seekable source, two queued strips | 10 | 9.9 | 5.3 | 26 | 241 |
| Seekable source, eight queued strips | 10 | 9.9 | 5.0 | 27 | 252 |
| Forward replay, temporary file, two queued strips | 10 | 10.1 | 5.1 | 64 | 631 |
| Seekable source, two queued strips | 50 | 10.0 | 5.2 | 28 | 1,330 |

The first two rows hold the decoded batch, extract each RGB16 page and call the existing PNG8 writer. The one-page test still hits the decoder's transient peak even with a streamed writer. This explains the difference from the [271 MiB result](OPTIMIZATION-REVIEW.md#1-where-memory-goes), which started with an already decoded image.

The strip prototype understands just this BMP layout. It reads bottom-up storage in reverse groups of 64 rows, fixes orientation and BGR order, and sends RGB8 to a PNG writer. Two queued strips hold at most 1.82 MiB of pixels plus active buffers and codec state. The stream and file tests share a warm OS cache. Increasing the queue capacity did little here. The queue need not fill when the consumer keeps up.

**Disk cost.** A forward-only transfer cannot yield the top of this bottom-up image until its end. The replay copied the source in 256 KiB blocks into a new seekable file, processed it, then removed it before the next page. It added 390 ms over ten pages, about 99.6 MiB of peak temporary storage and about 996 MiB of logical temporary writes. No durability flush was forced. On a top-down source, prefer direct rows. On a backend that already supplies a seekable file, reuse it if its lifetime permits. Always limit total staging bytes and clean up private files.

**Failure checks.** Stopping before any data, after one strip or around midpage, truncating the input, and failing a write through a 256-byte sink all returned errors, joined the worker and left no published or partial PNG. The sink simulates a short write. Disk exhaustion, rename failures, crash recovery, power loss, real callback cancellation and page ordering need separate tests.

### Applying this to ShinScan

1. Introduce a completed-page consumer with byte limits. Keep an adapter for full-page sources. Retire a full decode after a verified lossless backing store and a small overview are available. With Keep originals disabled, use an explicitly transient store and honor its cleanup policy. Pin unsaved data on failure. Pause safely or report capacity exhaustion before losing a page.
2. [WIA](../shinscan/crates/shinscan-devices/src/wia.rs) currently retains streams during download. Follow Microsoft's [GetNextStream](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wia_lh/nf-wia_lh-iwiatransfercallback-getnextstream) and [transfer messages](https://learn.microsoft.com/en-us/windows-hardware/drivers/image/wia-transfer-constants). Validate stream boundaries against device behavior before treating each end-of-stream as a complete page. Keep driver callbacks responsive. Preview strips can be replaced. Final pages must be acknowledged.
3. For [eSCL](../shinscan/crates/shinscan-devices/src/escl.rs), bound each response and release each decoded page before accumulating another. For [TWAIN](../shinscan/crates/shinscan-devices/src/twain.rs), test page handoff and helper memory together. Preserve native depth, palettes, profiles, extra channels and orientation. Fall back for unsupported layouts. The [libvips processing guidance](https://www.libvips.org/API/current/Developer-checklist.html) informed the sequential experiment.
4. Measure the complete app at 1, 10 and 50 distinct pages with real duplex order, slow disks and a backed-up writer. Include driver and helper processes, preview, edits, queues, CPU, GPU and OS cache. The 10 MiB figure is specific to the strip process. It is not a forecast of application memory or scanner throughput.

## 2. Temporary storage and panning

The [2026 PETRA III preprint](https://arxiv.org/abs/2608.00168) compares compression across heterogeneous scientific data. A [2026 infrared imaging paper](https://www.mdpi.com/2076-3417/16/2/1030) investigates adaptive prediction. Their images differ from paper scans. The transferable questions are how results vary by content and whether reversible prediction pays for itself. We tested simple horizontal differences and byte shuffling, informed by [Blosc2](https://github.com/Blosc/c-blosc2/blob/main/WHATS-NEW.rst). We did not reproduce either paper's pipeline.

The probe uses one file of independently readable tiles and an in-memory index, inspired by [Zarr indexed sharding](https://zarr-specs.readthedocs.io/en/latest/v3/codecs/sharding-indexed/index.html). Sizes include a **modeled** 16-byte index entry per tile. The prototype does not serialize the index or count filesystem overhead. Unprofitable compression falls back to raw bytes. Only tiles with every byte equal to 255 receive the implicit white tag on these opaque inputs. Full reconstruction passed byte equality in all 104 tile configurations per trial.

| Noisy RGB8 paper, 256² tiles | Bytes including index | Write ms | Full rebuild ms | Warm 256² view p95 ms |
|---|---:|---:|---:|---:|
| Raw | 12,583,936 | 3.24 | 3.69 | 0.082 |
| LZ4 | 7,513,675 | 23.75 | 7.56 | 0.358 |
| Zstandard 1 | 4,543,483 | 33.72 | 9.98 | 0.508 |
| Zstandard 3 | 4,794,673 | 40.33 | 12.32 | 0.680 |
| Horizontal difference + Zstandard 1 | 5,186,933 | 25.64 | 17.24 | 0.956 |

For Zstandard 1, the 128, 256, 512 and 1,024 pixel tiles took 0.271, 0.508, 1.430 and 3.605 ms at p95 respectively. Each test fetched all intersecting tiles for 64 deterministic view positions with no decoded cache. Larger tiles can waste work at the edges. Compare 128 and 256 with real viewport sizes, rotation and zoom before committing. Raw is attractive on a fast local disk when space allows. [lz4_flex](https://docs.rs/lz4_flex/latest/lz4_flex/) and the Rust implementation [zstd-native](https://docs.rs/zstd-native/latest/zstd_native/) trade CPU for space. Validate memory limits and interoperability before adoption.

- **White areas.** On clean RGB8, implicit white alone reduced 12,582,912 raw bytes to 7,865,344 including the index. Adding differences and Zstandard 1 brought that to 6,679 bytes. On noisy paper the same predictor hurt. Retain near-white pixels exactly in masters. Only whiten a derivative after review.
- **Gray16.** Separating low and high bytes before Zstandard 1 reduced the ramp from 7,226,379 to 4,928,316 bytes. Adding differences first gave 5,049,646 and slower decoding. Test shuffle alone on actual scanner data, especially noisy low bits.
- **Decoded memory.** A 256² viewport crossed the noisy RGB8 page in 32-pixel steps and returned along the same path. A least-recently-used cache of four 256² tiles reduced 422 fetches to 28 misses and 46.95 ms to 3.21 ms for the full traversal. Eight slots gave 24 misses. Sixteen gave 16, and 64 gave no further reduction. Four tiles cost 768 KiB and sixteen cost 3 MiB in decoded pixels alone. A hit only refreshes recency. No display, copying, compositing or GPU time is included.
- **Decision.** Start with a byte-bounded decoded cache around the viewport. Compare it with direct reads from verified masters in the app. Build a disposable indexed file only when repeated decoding justifies the extra writes. Include source revision, dimensions, layout and validation data. Recover from corrupt cache entries by rereading the master. Never discard the only copy of a page.

## 3. Lossless master candidates

Each synthetic input is 2,048². Clean paper uses white and dark colored bars. Noisy paper uses values 250–254 in the background. Gray16 uses a smooth ramp with low-bit noise and dark bars. The final row is a detailed generated RGB ramp with noise. It is labeled `photo` in the probe and contains no photograph.

| Input | Default PNG bytes | Unfiltered PNG bytes | Lossless JPEG XL bytes | Default PNG / JPEG XL decode ms |
|---|---:|---:|---:|---:|
| Clean RGB8 | 17,798 | 26,576 | 18,763 | 1.98 / 70.27 |
| Noisy RGB8 | 5,150,229 | 4,207,687 | 5,376,217 | 17.03 / 136.83 |
| Noisy Gray8 | 1,658,048 | 1,366,805 | 1,682,538 | 7.73 / 46.39 |
| Gray16 ramp | 4,675,591 | 7,992,626 | 4,173,014 | 16.63 / 44.64 |
| Detailed RGB8 ramp | 8,364,996 | 12,444,572 | 9,472,037 | 18.59 / 127.95 |

All 15 combinations recovered every sample exactly. [zune-jpegxl](https://docs.rs/zune-jpegxl/latest/zune_jpegxl/) encoded the Gray16 case in 16.94 ms, versus 99.41 ms for default PNG. Its file was 10.7% smaller. The independent [jxl-oxide](https://docs.rs/jxl-oxide/latest/jxl_oxide/) decoder took 2.7 times as long to reopen it. The PNG writer used zlib-rs. The JPEG XL results cover one encoder and decoder configuration. They do not characterize libjxl or the whole format. These whole-image tests operate in memory and cover samples only. There was no color-profile or DPI round trip here.

**Keep PNG and losslessly compressed TIFF in the first master comparison.** Try selecting the PNG filter from sample strips. Avoid encoding the whole page twice by default. Keep JPEG XL as a Gray16 candidate pending real scans, metadata, reader compatibility, memory, maintenance and comparison with TIFF predictors. The dedicated Originals folder remains a [proposal](EXPORT-PLAN.md#originals-and-storage). Existing masters are decoded scans, with no assurance of sensor RAW or exact transport bytes.

## 4. Reduction quality

For a 600 → 300 dpi reduction the output cutoff is 0.25 cycles per input pixel. A 16-bit 2,048 × 256 test used two vertical sine patterns, a 12,000 to 52,000 step aligned to an output boundary and a one-input-pixel line of 58,000 on 60,000 paper. Measurements are percentages of input contrast. Sine response uses mean-subtracted RMS over 1,000 interior output samples. The faint-line column measures peak contrast, not total ink. Values are computed in sample space.

| Half-size method | Detail at 0.15 ↑ | False pattern at 0.34 ↓ | Edge overshoot ↓ | Faint line |
|---|---:|---:|---:|---:|
| Exact 2 × 2 average | 89.10 | 48.17 | 0 | 50.00 |
| Bilinear | 70.74 | 11.18 | 0 | 37.50 |
| Cubic B-spline | 54.23 | 2.26 | 0 | 30.60 |
| Mitchell–Netravali | 76.81 | 10.20 | 0.74 | 39.10 |
| Catmull–Rom | 88.10 | 14.17 | 1.17 | 43.35 |
| Lanczos2 | 88.72 | 13.01 | 0.89 | 43.45 |
| Lanczos3 | 98.89 | 3.17 | 1.52 | 44.65 |
| Lanczos3 limited to nearest two input samples | 97.89 | 23.05 | 0 | 44.65 |
| Lanczos3 limited to nearest four input samples | 97.89 | 3.17 | 0 | 44.65 |

The standard kernels use [pic-scale](https://github.com/awxkee/pic-scale). The last two experiments clamp the result to the local input range on the measured rows, which are constant vertically. They explore anti-ringing, a technique also offered by [libplacebo](https://github.com/haasn/libplacebo/blob/master/docs/options.md). The clamp here is a simple independent experiment.

**Advance Lanczos3 with and without a wider local limit to the printed comparison.** Keep the area average as a reference. Zero overshoot on one step does not guarantee halo-free text. Sweep frequencies, orientations and subpixel offsets. Test 2D limits, color shifts, fine punctuation, pencil, paper texture, mixed photos and halftones. Compare linear-light and encoded samples. Check odd widths, fractional ratios, seams and any redaction boundary. Compare against direct optical 300 dpi using the same physical originals and scanner settings. Synthetic data cannot establish which capture mode is better on a particular device.

## Reproduction

Run the [PowerShell driver](benchmarks/run-storage-review.ps1) from the checkout root on Windows with PowerShell 7 and Rust. It copies the [Rust probe](benchmarks/storage-review.rs) to an isolated Cargo package under `shinscan/target`, seeds a separate lockfile, and may download crates. Add `-Offline` once cached. Allow about 3 GiB peak for the largest test, plus build and temporary storage. The driver skips the ten-page retained batch when free RAM is low.

```powershell
pwsh -NoProfile -File docs/benchmarks/run-storage-review.ps1 -Trials 3
```

Measured on Ryzen 7 9800X3D, 32 GB RAM, Rust 1.100.1, release profile, three Rayon threads. Tables give column medians over three fixed-order runs, with no forced cache eviction. Timings are directional. Each acquisition case used a separate process. The driver polls Windows peak working set and current private bytes with a 4 ms sleep. Sampling can miss transient allocations. No per-codec peak memory claim follows from the shared cache process.

[Log](benchmarks/storage-results.txt) fields after each record type, in order

- Acquisition modes `batch`, `native`, `one`, `q0/q2/q8` and `spool2` give pages, first save ms, all saves ms, verify and cleanup ms, peak working MiB, sampled private MiB.
- `whole` gives fixture, codec, raw bytes, encoded bytes, encode µs, decode µs.
- `tiles` gives fixture, tile width, codec, estimated indexed bytes, write µs, full rebuild µs, median view µs, p95 view µs. `z1` and `z3` are Zstandard levels.
- `pan` gives capacity in tiles, requests, misses, final retained pixel bytes and traversal µs.
- `quality` gives filter, detail, false pattern, overshoot and line contrast in percent.
