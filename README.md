<p align="center">
  <img src="shinscan/app/assets/shinscan-icon.png" alt="ShinScan" width="128" height="128">
</p>

<h1 align="center">ShinScan</h1>

<p align="center">
  A full-Rust native desktop document scanner built on <a href="third_party/rune">Rune</a> — fast, non-destructive, and clean.
</p>

---

## Highlights

- **Non-destructive per-page pipeline:** Every acquired scan keeps its raw image intact; document type, crop, deskew, rotation, color mode, levels, curves, cleanup, and sheet layout are stored independently per page and re-rendered live.
- **Multi-backend scanner discovery:** Parallel discovery and automatic failover across **eSCL** (network/AirScan), **TWAIN** (64-bit and 32-bit helper), **WIA 2.0**, plus a built-in demo scanner (`SHINSCAN_DEMO=glass`).
- **Smart A4 sheet placement:** Full-page documents default to seamless **A4 Blend** (clean white paper without clipping fine footers), while receipts and cards default to **A4 Embed** (preserving real physical item bounds inside an A4 PDF page) — plus single-page or multi-page binder PDF/TIFF/PNG/JPEG export.
- **Independent capture and export resolution.** Scan at 600 dpi when the device supports it and choose **Up to 300 dpi** for smaller copies. Lower-resolution pages keep their original pixels. PNG and TIFF support Gray 8 and Gray 16. PNG and PDF support packed 1-bit black and white.
- **Verified originals.** With Keep originals enabled, ShinScan saves the scanner-delivered pixels in a dedicated session folder. It compares the stored samples and density before publishing each master and recording its checksum. See the [current spec](docs/SPEC.md) and [export plan](docs/EXPORT-PLAN.md).
- **Native Rust UI:** Pure upstream Rune UI with monochrome Dark/Light themes, configurable workspace layouts (`List`, `Tabs`, `Icon bar` + `Top` or `Sidebar` capture bar), A/B compare (`Split`, `Side by side`, `Before`, `After`), and interactive crop/brush/color-sampler tools.

## Workspace Layout

- `shinscan/app/` — Desktop application (`shinscan.exe`) and icon assets ([`shinscan.svg`](shinscan/app/assets/shinscan.svg), [`shinscan.ico`](shinscan/app/assets/shinscan.ico))
- `shinscan/crates/shinscan-image/` — Pure-Rust scanning pipeline (crop, deskew, cleanup, levels/curves, A4 placement, PDF/TIFF/PNG/JPEG export)
- `shinscan/crates/shinscan-gpu/` — GPU-accelerated preview rendering
- `shinscan/crates/shinscan-devices/` — eSCL, TWAIN, WIA, and test scanner backends
- `shinscan/crates/shinscan-settings/` — Persistent app preferences and per-page recipes
- `third_party/rune/` — Upstream Rune native UI framework

## Build & Verify

On Windows use PowerShell 7, Rust with the MSVC toolchain and the Visual Studio C++ build tools. From a Git checkout, run `git submodule update --init --recursive` to populate the pinned Rune source. A full handover archive already includes Rune.

Run these commands from the repository root. The Windows preflight checks for the x64 DirectX Shader Compiler library at `shinscan/target/release/dxcompiler.dll`. Place it beside the executable before running preflight. For 32-bit TWAIN drivers, install the `i686-pc-windows-msvc` Rust target and run `pwsh -File shinscan/tools/build-twain32.ps1` after building the release app.

```powershell
# Full verification suite (release build, unit tests, 6 layout modes, narrow/min window checks)
pwsh -File shinscan\tools\preflight.ps1

# Launch release build
.\shinscan\target\release\shinscan.exe
```
