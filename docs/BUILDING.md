# Build ShinScan

ShinScan is written in Rust and drawn with [Rune](https://github.com/anomalyco/rune), which the clone brings along. So far it is only built and tested on Windows.

## What you need

- Windows 10 or 11 (64-bit)
- [Rust](https://rustup.rs) with the MSVC toolchain
- The Visual Studio C++ build tools and the Windows 11 SDK (10.0.26100 or newer)
- PowerShell 7

## Build

```powershell
git clone --recurse-submodules https://github.com/garysassano/shinscan.git
cd shinscan
rustup target add i686-pc-windows-msvc
pwsh -File shinscan/tools/package.ps1
```

The app is then in `shinscan/target/package`. Keep the files in it together. The 32-bit target is for the helper that talks to older TWAIN drivers.

## Remove

Delete the folder. Your settings are in `%APPDATA%\ShinScan`, and you can delete that too. Your scans stay where they are.

## Work on it

The [spec](SPEC.md) describes how ShinScan works inside, the [list of controls](CONTROLS.md) where everything is in the window. Before handing over a build, run the checks:

```powershell
pwsh -File shinscan/tools/preflight.ps1
```
