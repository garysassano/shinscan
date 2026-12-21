# Reproduce the Windows scan measurements in an isolated Cargo package.
# The package reads the public feeder test and synthetic pixels only.
[CmdletBinding()]
param([switch]$Offline)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$lab = Join-Path $root 'shinscan/target/scan-review-edc8b11'
$source = Join-Path $lab 'src'
[void][System.IO.Directory]::CreateDirectory($source)
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'scan-review.rs') -Destination (Join-Path $source 'main.rs')
if (!(Test-Path -LiteralPath (Join-Path $lab 'Cargo.lock'))) {
    Copy-Item -LiteralPath (Join-Path $root 'shinscan/Cargo.lock') -Destination (Join-Path $lab 'Cargo.lock')
}
@'
[package]
name = "scan-review"
version = "0.1.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
shinscan-image = { path = "../../../shinscan/crates/shinscan-image" }
hayro = "=0.10.0"
tiff = "=0.10.3"
png = "=0.18.1"
fax = "=0.2.7"
flate2 = "=1.1.11"
jpeg-encoder = "=0.6.1"
jpeg-decoder = { version = "=0.3.2", default-features = false }
jbig2enc-rust = { version = "=0.6.4", default-features = false, features = ["encode"], optional = true }
hayro-jbig2 = { version = "=0.5.0", optional = true }
fast_image_resize = {version = "=6.2.0", optional = true}
pic-scale = {version = "=0.7.17", default-features = false, features = ["sse","avx"], optional = true}
[features]
resize = ["dep:fast_image_resize","dep:pic-scale"]
jbig = ["dep:jbig2enc-rust","dep:hayro-jbig2"]
zrs = ["flate2/zlib-rs"]
'@ | Set-Content -LiteralPath (Join-Path $lab 'Cargo.toml') -Encoding utf8

function Measure-ScanReviewProcess([string]$Binary, [string]$Mode) {
    $proc = [System.Diagnostics.Process]::new()
    try {
        $proc.StartInfo.FileName = $Binary
        $proc.StartInfo.Arguments = $Mode
        $proc.StartInfo.UseShellExecute = $false
        $proc.StartInfo.CreateNoWindow = $true
        $proc.StartInfo.RedirectStandardOutput = $true
        $null = $proc.Start()
        [long]$peak = 0
        [long]$privateBytes = 0
        while (!$proc.HasExited) {
            $proc.Refresh()
            try {
                $peak = [Math]::Max($peak, $proc.PeakWorkingSet64)
                $privateBytes = [Math]::Max($privateBytes, $proc.PrivateMemorySize64)
            } catch {
                if (!$proc.HasExited) { throw }
            }
            Start-Sleep -Milliseconds 4
        }
        $proc.WaitForExit()
        if ($proc.ExitCode -ne 0) { throw "Probe failed for $Mode" }
        $output = $proc.StandardOutput.ReadToEnd().Trim()
        Write-Output "$output,$([Math]::Round($peak/1MB,1)),$([Math]::Round($privateBytes/1MB,1))"
    } finally {
        $proc.Dispose()
    }
}

$oldThreads = $env:RAYON_NUM_THREADS
$oldSkip = $env:SKIP_RGB
Push-Location -LiteralPath $lab
try {
    $env:RAYON_NUM_THREADS = '3'
    $env:SKIP_RGB = $null
    $extra = @()
    if ($Offline) { $extra += '--offline' }
    foreach ($features in 'jbig,resize','jbig,resize,zrs') {
        Write-Output "Features $features"
        cargo build --release -j 4 --target-dir target --features $features @extra
        if ($LASTEXITCODE -ne 0) { throw 'Probe build failed' }
        $binary = (Resolve-Path -LiteralPath 'target/release/scan-review.exe').Path
        & $binary
        if ($LASTEXITCODE -ne 0) { throw 'Codec checks failed' }
        if ($features -eq 'jbig,resize') {
            Write-Output 'Optional PNG bytes, mode, elapsed ms (resize in us), peak working set MiB, sampled private MiB'
            foreach ($mode in 'base','save8','stream8','clean','specks','sharpen','grain','descreen','box2','pic','fir','pic-odd','fir-odd') {
                Measure-ScanReviewProcess -Binary $binary -Mode $mode
            }
        }
    }
} finally {
    $env:RAYON_NUM_THREADS = $oldThreads
    $env:SKIP_RGB = $oldSkip
    Pop-Location
}
