# Builds the 32-bit TWAIN helper and puts it beside the app as shinscan-twain32.exe (DESIGN §5:
# 32-bit-only TWAIN drivers, and Windows' twain_32.dll). Needs: rustup target add i686-pc-windows-msvc
param([string]$Profile = "release")
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot)
cargo build --profile $Profile -j 6 -p shinscan-twain --target i686-pc-windows-msvc
Copy-Item "target/i686-pc-windows-msvc/$Profile/shinscan-twain.exe" "target/$Profile/shinscan-twain32.exe" -Force
