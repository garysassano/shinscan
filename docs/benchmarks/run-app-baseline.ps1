# Reproducible whole-app release benchmark driver (Windows PowerShell 7).
# Exercises the real shinscan-devices Registry, app jobs, binder, original verifier, and exporters.
[CmdletBinding()]
param(
    [ValidateRange(1, 10)][int]$Trials = 3,
    [string]$Tag = 'baseline',
    [int]$MaxRssMiB = 4500,
    [string]$OutDir = '',
    [switch]$Quick
)
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $root 'docs/benchmarks/results'
}
[void][System.IO.Directory]::CreateDirectory($OutDir)

$oldRayon = $env:RAYON_NUM_THREADS
$env:RAYON_NUM_THREADS = if ($env:RAYON_NUM_THREADS) { $env:RAYON_NUM_THREADS } else { '3' }

Push-Location (Join-Path $root 'shinscan')
try {
    cargo build --release --locked --example app_bench -j 4
    if ($LASTEXITCODE -ne 0) { throw 'app_bench build failed' }
} finally {
    Pop-Location
}

$bin = (Resolve-Path (Join-Path $root 'shinscan/target/release/examples/app_bench.exe')).Path
$gitRev = (git -C $root rev-parse --short=12 HEAD).Trim()
$runeRev = (git -C (Join-Path $root 'third_party/rune') rev-parse --short=12 HEAD).Trim()
$rustVer = (rustc --version).Trim()
$stamp = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
$rawJson = Join-Path $OutDir "$Tag-$stamp.jsonl"
$csvOut = Join-Path $OutDir "$Tag-$stamp.csv"

@{
    type = 'meta'
    tag = $Tag
    timestamp_utc = $stamp
    git_rev = $gitRev
    rune_rev = $runeRev
    rustc = $rustVer
    os = [System.Environment]::OSVersion.VersionString
    rayon_threads = [int]$env:RAYON_NUM_THREADS
    max_rss_mib = $MaxRssMiB
} | ConvertTo-Json -Compress | Set-Content -LiteralPath $rawJson -Encoding utf8

'scenario,trial,pages,dpi,duplex,profile,cutoff_page,fixture_hash,first_usable_ms,first_verified_ms,final_save_ms,capture_peak_rss_mib,capture_priv_mib,idle_rss_mib,idle_tracked_mib,edit_p95_ms,zoom_p95_ms,gpu_est_mib,export_bytes,export_ms,export_delta_rss_mib,peak_disk_mib,ext_peak_rss_mib,ext_peak_priv_mib' |
    Set-Content -LiteralPath $csvOut -Encoding utf8

function Invoke-BenchCase([string]$Name, [int]$CaseTrials, [string[]]$ExtraArgs) {
    for ($t = 1; $t -le $CaseTrials; $t++) {
        $work = Join-Path $env:TEMP ("shinscan-bench-$Name-t$t-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
        $prefs = Join-Path $work 'prefs'
        [void][System.IO.Directory]::CreateDirectory($prefs)
        $argsList = @('--scenario', $Name, '--work-dir', $work, '--max-rss-mib', "$MaxRssMiB") + $ExtraArgs
        $p = [System.Diagnostics.Process]::new()
        try {
            $p.StartInfo.FileName = $bin
            foreach ($a in $argsList) { [void]$p.StartInfo.ArgumentList.Add($a) }
            $p.StartInfo.Environment['RUNE_PREFS_DIR'] = $prefs
            $p.StartInfo.UseShellExecute = $false
            $p.StartInfo.CreateNoWindow = $true
            $p.StartInfo.RedirectStandardOutput = $true
            $null = $p.Start()
            [long]$peakWs = 0
            [long]$peakPriv = 0
            while (!$p.HasExited) {
                $p.Refresh()
                try {
                    $peakWs = [Math]::Max($peakWs, $p.PeakWorkingSet64)
                    $peakPriv = [Math]::Max($peakPriv, $p.PrivateMemorySize64)
                } catch {
                    if (!$p.HasExited) { throw }
                }
                Start-Sleep -Milliseconds 10
            }
            $p.WaitForExit()
            if ($p.ExitCode -ne 0) { throw "app_bench failed for $Name (exit $($p.ExitCode))" }
            $jsonText = $p.StandardOutput.ReadToEnd().Trim()
            $obj = $jsonText | ConvertFrom-Json
            $extWs = [Math]::Round($peakWs / 1MB, 1)
            $extPriv = [Math]::Round($peakPriv / 1MB, 1)
            $obj | Add-Member -NotePropertyName type -NotePropertyValue 'run' -Force
            $obj | Add-Member -NotePropertyName trial -NotePropertyValue $t -Force
            $obj | Add-Member -NotePropertyName ext_peak_rss_mib -NotePropertyValue $extWs -Force
            $obj | Add-Member -NotePropertyName ext_peak_priv_mib -NotePropertyValue $extPriv -Force
            ($obj | ConvertTo-Json -Depth 10 -Compress) | Add-Content -LiteralPath $rawJson -Encoding utf8
            $trackedMiB = [Math]::Round(($obj.phases.idle.tracked_bytes_by_owner.total) / 1MB, 1)
            $gpuMiB = [Math]::Round(($obj.phases.zoom.gpu_residency_est_bytes) / 1MB, 1)
            $diskMiB = [Math]::Round(($obj.phases.capture.disk_peak_bytes) / 1MB, 1)
            $cutoff = if ($obj.cutoff) { $obj.cutoff.at_page } else { '' }
            "$($obj.scenario.name),$t,$($obj.scenario.pages),$($obj.scenario.dpi),$($obj.scenario.duplex),$($obj.scenario.profile),$cutoff,$($obj.fixture_batch_hash),$($obj.phases.capture.first_usable_ms),$($obj.phases.capture.first_verified_ms),$($obj.phases.capture.final_save_ms),$($obj.phases.capture.peak_rss_mib),$($obj.phases.capture.private_mib),$($obj.phases.idle.rss_mib),$trackedMiB,$($obj.phases.edit.p95_ms),$($obj.phases.zoom.p95_ms),$gpuMiB,$($obj.phases.export.export_bytes),$($obj.phases.export.elapsed_ms),$($obj.phases.export.export_delta_rss_mib),$diskMiB,$extWs,$extPriv" |
                Add-Content -LiteralPath $csvOut -Encoding utf8
            Write-Output "  [$Name trial $t/$CaseTrials] ext_ws=${extWs}MiB ext_priv=${extPriv}MiB hash=$($obj.fixture_batch_hash) cutoff=$cutoff"
        } finally {
            $p.Dispose()
            Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

try {
    Invoke-BenchCase 'p1_300_mixed'     $Trials @('--pages','1','--dpi','300','--profile','mixed')
    Invoke-BenchCase 'p1_300_gray8'     $Trials @('--pages','1','--dpi','300','--profile','gray8')
    Invoke-BenchCase 'p1_300_gray16'    $Trials @('--pages','1','--dpi','300','--profile','gray16')
    Invoke-BenchCase 'p1_300_rgb16'     $Trials @('--pages','1','--dpi','300','--profile','rgb16')
    Invoke-BenchCase 'p1_300_unequal'   $Trials @('--pages','1','--dpi','300','--profile','unequal')
    Invoke-BenchCase 'p1_600_rgb8'      $Trials @('--pages','1','--dpi','600','--profile','rgb8')
    Invoke-BenchCase 'p1_600_rgb16'     $Trials @('--pages','1','--dpi','600','--profile','rgb16')
    Invoke-BenchCase 'p10_300_simplex'  $Trials @('--pages','10','--dpi','300','--profile','mixed')
    Invoke-BenchCase 'p10_300_duplex'   $Trials @('--pages','10','--dpi','300','--duplex','--profile','mixed')
    Invoke-BenchCase 'p10_600_simplex'  $Trials @('--pages','10','--dpi','600','--profile','mixed')
    Invoke-BenchCase 'p10_600_slowdisk' 1       @('--pages','10','--dpi','600','--profile','rgb8','--slow-disk-ms','80')
    if (-not $Quick) {
        Invoke-BenchCase 'p50_300_simplex' 1 @('--pages','50','--dpi','300','--profile','mixed')
        Invoke-BenchCase 'p50_300_duplex'  1 @('--pages','50','--dpi','300','--duplex','--profile','mixed')
        Invoke-BenchCase 'p50_600_simplex' 1 @('--pages','50','--dpi','600','--profile','mixed')
        Invoke-BenchCase 'p50_600_duplex'  1 @('--pages','50','--dpi','600','--duplex','--profile','mixed')
        Invoke-BenchCase 'p1_1200_stress'  1 @('--pages','1','--dpi','1200','--profile','stress1200')
    }
} finally {
    $env:RAYON_NUM_THREADS = $oldRayon
}
Write-Output "Raw JSONL: $rawJson"
Write-Output "CSV:       $csvOut"
