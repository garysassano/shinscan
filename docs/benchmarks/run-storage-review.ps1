# Windows PowerShell 7. Uses only synthetic data. No scanner or application launch.
[CmdletBinding()]
param([switch]$Offline, [ValidateRange(1,10)][int]$Trials = 1)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$lab = Join-Path $root 'shinscan/target/storage-review-edc8b11'
$source = Join-Path $lab 'src'
[void][System.IO.Directory]::CreateDirectory($source)
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'storage-review.rs') -Destination (Join-Path $source 'main.rs')
if (!(Test-Path -LiteralPath (Join-Path $lab 'Cargo.lock'))) {
    Copy-Item -LiteralPath (Join-Path $root 'shinscan/Cargo.lock') -Destination (Join-Path $lab 'Cargo.lock')
}
@'
[package]
name = "storage-review"
version = "0.1.0"
edition = "2024"
publish = false
[workspace]
[dependencies]
shinscan-devices = { path = "../../../shinscan/crates/shinscan-devices" }
shinscan-image = { path = "../../../shinscan/crates/shinscan-image" }
png = "=0.18.1"
flate2 = {version = "=1.1.11", features = ["zlib-rs"]}
lz4_flex = "=0.14.2"
zstd-native = "=0.2.2"
zune-jpegxl = {version = "=0.5.4", default-features = false, features = ["std"]}
zune-core = "=0.5.5"
jxl-oxide = {version = "=0.12.6", default-features = false}
pic-scale = {version = "=0.7.17", default-features = false, features = ["sse","avx"]}
'@ | Set-Content -LiteralPath (Join-Path $lab 'Cargo.toml') -Encoding utf8

function Measure-StorageReview {
    $bin=(Resolve-Path .\target\release\storage-review.exe).Path
    foreach ($mode in 'fail','batch 1','one 1','native 1','q2 1','batch 10','one 10','native 10','q0 10','q2 10','q8 10','spool2 10','q2 50'){
      if ($mode -eq 'batch 10' -and (Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory -lt 6500000) {Write-Output 'Skipped batch 10 for RAM headroom';continue}
      $p=[System.Diagnostics.Process]::new()
      $p.StartInfo.FileName=$bin
      $p.StartInfo.Arguments=$mode
      $p.StartInfo.UseShellExecute=$false
      $p.StartInfo.CreateNoWindow=$true
      $p.StartInfo.RedirectStandardOutput=$true
      $null=$p.Start()
      [long]$peak=0
      [long]$priv=0
      while(!$p.HasExited){
       $p.Refresh()
       try { $peak=[Math]::Max($peak,$p.PeakWorkingSet64); $priv=[Math]::Max($priv,$p.PrivateMemorySize64) }catch { if(!$p.HasExited){throw} }
       Start-Sleep -Milliseconds 4
      }
      $p.WaitForExit()
      if($p.ExitCode -ne 0){throw $mode}
      Write-Output "$($p.StandardOutput.ReadToEnd().Trim()),$(($peak/1MB).ToString('F1',[cultureinfo]::InvariantCulture)),$(($priv/1MB).ToString('F1',[cultureinfo]::InvariantCulture))"
      $p.Dispose()
    }
}

$previous = $env:RAYON_NUM_THREADS
Push-Location -LiteralPath $lab
try {
    $env:RAYON_NUM_THREADS = '3'
    $extra = @()
    if ($Offline) { $extra += '--offline' }
    cargo build --release -j 4 --target-dir target @extra
    if ($LASTEXITCODE -ne 0) { throw 'Storage review build failed' }
    for ($i = 1; $i -le $Trials; $i++) {
        Write-Output "trial,$i"
        Measure-StorageReview
        foreach ($mode in 'cache', 'quality') {
            & .\target\release\storage-review.exe $mode
            if ($LASTEXITCODE -ne 0) { throw "Storage review failed in $mode" }
        }
    }
} finally {
    $env:RAYON_NUM_THREADS = $previous
    Pop-Location
}
