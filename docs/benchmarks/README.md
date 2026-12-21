# ShinScan Whole-App & Subsystem Benchmarks

Reproducible release-mode runners exercising the real `shinscan-devices::Registry`, `shinscan` jobs, binder, verified originals writer, GPU residency estimator, tile cache, and exporters.

## Whole-App Benchmark (`app_bench`)

Generates deterministic, on-demand synthetic pages (numbered distinct A4 pages at 300/600/1200 dpi, simplex/duplex, Gray8, Gray16 with meaningful low bytes, RGB8, RGB16, odd widths, rotated unequal DPI, blank backs, slow-disk delay, photo/noise/faint footer/tiny punctuation/colored stamp) without retaining source fixtures in memory.
Each run uses isolated temporary preferences, originals, cache, and export folders and stops safely before memory exhaustion if a cutoff is reached.

### Linux / WSL

```bash
# Build app_bench and run the full baseline/final suite (3 trials on representative cases)
./docs/benchmarks/run-app-baseline.sh --tag my-run --trials 3

# Quick subset (1-page and 10-page profiles)
./docs/benchmarks/run-app-baseline.sh --tag quick --trials 1 --quick

# Summarize any saved JSONL into a Markdown table (median + range)
./docs/benchmarks/summarize-results.sh docs/benchmarks/results/<file>.jsonl
```

Override the in-app CPU residency budget for deterministic eviction testing with `SHINSCAN_MEMORY_BUDGET_MIB=512` (or lower).
Raw JSONL and CSV outputs are written under `docs/benchmarks/results/`.

### Windows (PowerShell)

```powershell
pwsh -NoProfile -File docs/benchmarks/run-app-baseline.ps1 -Tag my-run -Trials 3
```

## Stage 4 Tile & Master Read Benchmark (`tile_bench`)

Compares 256 px vs 512 px 1:1 full-detail zoom tiles on a 1200 dpi A4 scan (`9921 × 14031`) across 16384 and 4096 GPU adapter limits, plus direct verified-master reads (PNG8 & TIFF16) vs disposable indexed `DiskTileCache` codecs (`Raw`, `Flate1`, `ShuffleDeltaFlate1`).

```bash
cd shinscan
cargo run --release --locked --example tile_bench -p shinscan
```

## Stage 5 Codec & Lossless Size Trials (`stage5_trials`)

Benchmarks PNG filter selection, TIFF Deflate horizontal differencing (`Predictor = 2`), PDF Flate PNG row predictors (`/Predictor 12` / `15`), JPEG direct row streaming + optimized Huffman tables (`max_diff = 0` check), CCITT Group 4 vs Flate 1-bit B&W PDF (with Ghostscript pixel-identity verification), sparse Blend white-margin omission, and exact palette PNG across representative fixtures.

```bash
cd shinscan
cargo run --release --locked --example stage5_trials -p shinscan-image
```
