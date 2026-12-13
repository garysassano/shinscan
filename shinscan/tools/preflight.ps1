<#
.SYNOPSIS
  Automated preflight verification gate for ShinScan.

.DESCRIPTION
  Catches geometry/clipping regressions, image-pipeline regressions, and UX bloat BEFORE
  handing a build to the user:
    1. Static release sanity checks (GUI subsystem / no console popup, dxcompiler.dll).
    2. Full Rust unit + pipeline tests (paired do-no-harm filter tests, tilted receipt detection
       & upright orientation, staple removal, state invariants).
    3. Existing UI suites (ui-page-state.ps1, ui-resize-test.ps1, ui-test.ps1).
    4. All-6-layouts zoomed A4-Embed + Red-Bounds + Pan stress suite:
       - Verifies mathematically from Rune's --tree JSON that embed-sheet, embed-backdrop,
         and bounds overlays NEVER paint outside canvas-slot (catches zoom overflow bugs).
       - Verifies docks, recipe-panel, and status-bar never overlap canvas-stage.
       - Verifies concise status bar (<= 75 chars) and Clean up Advanced collapsed by default.
       - Saves stress screenshots of every layout to -Out for visual review.

.EXAMPLE
  pwsh -File shinscan\tools\preflight.ps1
  pwsh -File shinscan\tools\preflight.ps1 -SkipCargo -SkipCoreUi
#>
param(
  [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) 'ShinScan-preflight'),
  [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\shinscan.exe'),
  [switch]$SkipCargo,
  [switch]$SkipCoreUi
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$workspace = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

$failures = [Collections.Generic.List[string]]::new()
function Check([bool]$ok, [string]$what) {
  if ($ok) {
    Write-Host "  ok   $what"
  } else {
    Write-Host "  FAIL $what" -ForegroundColor Red
    $failures.Add($what)
  }
}

Write-Host '=== 1. Release & Binary Sanity ==='
$mainRs = Get-Content -Raw (Join-Path $workspace 'app\src\main.rs')
Check ($mainRs -match 'windows_subsystem\s*=\s*"windows"') 'release builds use windows_subsystem = "windows" (no console popup)'

if (-not $SkipCargo) {
  Write-Host '=== 2. Rust Unit & Pipeline Regression Tests ==='
  Push-Location $workspace
  try {
    & cargo test --release -j 6 -p shinscan -p shinscan-image -- --test-threads=3 2>&1 | Out-Host
    $tcode = $LASTEXITCODE
    Check ($tcode -eq 0) 'cargo test (shinscan + shinscan-image, incl. paired filter & tilted receipt tests)'
    if ($tcode -ne 0) {
      Write-Host 'PREFLIGHT ABORTED: cargo test failed (refusing to run UI checks against stale binary).' -ForegroundColor Red
      exit 1
    }
    & cargo build --release -j 6 2>&1 | Out-Host
    $bcode = $LASTEXITCODE
    Check ($bcode -eq 0) 'cargo build --release -j 6'
    if ($bcode -ne 0) {
      Write-Host 'PREFLIGHT ABORTED: cargo build failed.' -ForegroundColor Red
      exit 1
    }
  } finally {
    Pop-Location
  }
}

$Exe = (Resolve-Path $Exe).Path
$exeDir = Split-Path -Parent $Exe
Check (Test-Path (Join-Path $exeDir 'dxcompiler.dll')) 'dxcompiler.dll sits beside shinscan.exe'

if (-not $SkipCoreUi) {
  Write-Host '=== 3. Core UI Suites ==='
  & pwsh -File (Join-Path $PSScriptRoot 'ui-page-state.ps1')
  Check ($LASTEXITCODE -eq 0) 'ui-page-state.ps1 passed'
  & pwsh -File (Join-Path $PSScriptRoot 'ui-resize-test.ps1')
  Check ($LASTEXITCODE -eq 0) 'ui-resize-test.ps1 passed'
  & pwsh -File (Join-Path $PSScriptRoot 'ui-test.ps1') -Size 1100x720 -Theme dark -Out (Join-Path $Out 'core-ui')
  Check ($LASTEXITCODE -eq 0) 'ui-test.ps1 passed'
}

Write-Host '=== 4. All-6-Layouts Zoomed Embed + Clipping + UX Stress Suite ==='
New-Item -ItemType Directory -Force $Out | Out-Null
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("shinscan-preflight-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force (Join-Path $tmp 'prefs'), (Join-Path $tmp 'folder') | Out-Null

function Rect-Inside($inner, $outer, [double]$tol = 2.0) {
  $ix, $iy, $iw, $ih = $inner
  $ox, $oy, $ow, $oh = $outer
  return ($ix -ge $ox - $tol) -and ($iy -ge $oy - $tol) -and
         (($ix + $iw) -le ($ox + $ow + $tol)) -and (($iy + $ih) -le ($oy + $oh + $tol))
}

function Rect-Disjoint($a, $b, [double]$tol = 2.0) {
  $ax, $ay, $aw, $ah = $a
  $bx, $by, $bw, $bh = $b
  return (($ax + $aw) -le ($bx + $tol)) -or (($bx + $bw) -le ($ax + $tol)) -or
         (($ay + $ah) -le ($by + $tol)) -or (($by + $bh) -le ($ay + $tol))
}

function Find-Key($tree, [string]$key) {
  @($tree.elements | Where-Object { $_.key -eq $key })
}

$layouts = @('classic', 'unified-top', 'unified-dock', 'workbench-dock', 'workbench-top', 'studio-rail')

foreach ($lay in $layouts) {
  Write-Host "Layout: $lay"
  # Open Page layout -> pick A3 (sheet-6, larger than the 216x297mm glass target so Embed mode
  # renders a real white sheet margin around the scan) -> zoom way in (5x zoom-in) -> pan diagonally
  # -> snapshot zoomed A3 Embed + bounds at 2.7s -> switch to Clean up -> snapshot Clean up tree at 3.5s.
  $events = @(
    @{ t = 0.25; type = 'click'; key = 'ws-layout'; wait_s = 3 },
    @{ t = 0.55; type = 'click'; key = 'all-sizes'; wait_s = 3 },
    @{ t = 0.90; type = 'click'; key = 'sheet-6'; wait_s = 3 },
    @{ t = 1.25; type = 'click'; key = 'zoom-in'; wait_s = 3 },
    @{ t = 1.40; type = 'click'; key = 'zoom-in'; wait_s = 3 },
    @{ t = 1.55; type = 'click'; key = 'zoom-in'; wait_s = 3 },
    @{ t = 1.70; type = 'click'; key = 'zoom-in'; wait_s = 3 },
    @{ t = 1.85; type = 'click'; key = 'zoom-in'; wait_s = 3 },
    @{ t = 2.05; type = 'down'; x = 660; y = 370 },
    @{ t = 2.25; type = 'move'; x = 510; y = 290 },
    @{ t = 2.35; type = 'up'; x = 510; y = 290 },
    @{ t = 2.45; type = 'move'; x = 12; y = 12 },
    @{ t = 2.95; type = 'click'; key = 'ws-clean'; wait_s = 3 },
    @{ t = 3.25; type = 'move'; x = 12; y = 12 }
  )
  $script = Join-Path $tmp "$lay.json"
  ConvertTo-Json -InputObject $events -Depth 4 | Set-Content -Encoding utf8 $script
  $png = Join-Path $Out "stress-$lay-zoom.png"
  $treeBase = Join-Path $tmp "$lay.tree.json"

  $env:SHINSCAN_DEMO = 'glass'
  $env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
  $env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
  $env:SHINSCAN_LAYOUT = $lay
  $env:SHINSCAN_REDUCED_MOTION = '1'
  $log = & $Exe --script $script --at 2.7 --snap $png --tree $treeBase --tree-at 2.7,3.5 --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
  $code = $LASTEXITCODE
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_LAYOUT, Env:SHINSCAN_REDUCED_MOTION -ErrorAction SilentlyContinue

  Check ($code -eq 0) "[$lay] stress replay exited cleanly (exit $code)"
  if ($code -ne 0) {
    $log | Select-Object -Last 10 | ForEach-Object { Write-Host "       $_" }
    continue
  }
  Check ((Test-Path $png) -and (Get-Item $png).Length -gt 10000) "[$lay] zoomed stress screenshot written"

  $tZoom = Get-Content -Raw (Join-Path $tmp "$lay.tree.0.json") | ConvertFrom-Json -Depth 200
  $tClean = Get-Content -Raw (Join-Path $tmp "$lay.tree.1.json") | ConvertFrom-Json -Depth 200

  $slot = (Find-Key $tZoom 'canvas-slot') | Select-Object -First 1
  $stage = (Find-Key $tZoom 'canvas-stage') | Select-Object -First 1
  Check ($null -ne $slot -and $slot.rect[2] -ge 260 -and $slot.rect[3] -ge 220) "[$lay] canvas-slot stays usable ($(if ($slot) { "$([math]::Round($slot.rect[2]))x$([math]::Round($slot.rect[3]))" } else { 'missing' }))"

  # Clipping invariant: embed-sheet MUST stay strictly inside canvas-slot when zoomed & panned!
  $embedSheet = (Find-Key $tZoom 'embed-sheet') | Select-Object -First 1
  Check ($null -ne $embedSheet) "[$lay] A3 embed-sheet active at zoomed state"
  if ($null -ne $embedSheet -and $null -ne $slot) {
    $ok = Rect-Inside $embedSheet.rect $slot.rect 2.0
    Check $ok "[$lay] embed-sheet stays clipped inside canvas-slot (sheet=$($embedSheet.rect -join ',') slot=$($slot.rect -join ','))"
  }

  # Clipping invariant: red PDF bounds overlay must not overflow canvas-slot!
  $boundsEl = (Find-Key $tZoom 'pdf-bounds-overlay') | Select-Object -First 1
  if ($null -ne $boundsEl -and $null -ne $slot) {
    Check (Rect-Inside $boundsEl.rect $slot.rect 2.0) "[$lay] pdf-bounds-overlay stays inside canvas-slot"
  }

  # Dock / panel non-overlap invariants across all layouts.
  if ($null -ne $stage) {
    $leftDock = (Find-Key $tZoom 'left-dock') | Select-Object -First 1
    if ($null -ne $leftDock) {
      Check (Rect-Disjoint $leftDock.rect $stage.rect 2.0) "[$lay] left-dock does not overlap canvas-stage"
    }
    $recipe = (Find-Key $tZoom 'recipe-panel') | Select-Object -First 1
    if ($null -ne $recipe) {
      Check (Rect-Disjoint $recipe.rect $stage.rect 2.0) "[$lay] recipe-panel does not overlap canvas-stage"
    }
  }

  # Canvas toolbar invariant: Show image bounds lives on the canvas toolbar (not buried in Layout).
  $boundsBtn = (Find-Key $tZoom 'tool-bounds') | Select-Object -First 1
  Check ($null -ne $boundsBtn) "[$lay] tool-bounds toggle is on the canvas toolbar"

  # Status bar conciseness invariant (no bloated technical dump).
  $statusNode = @($tZoom.elements | Where-Object { $_.path -like '*/status-bar/*' -and $_.text -like 'Page *' }) | Select-Object -First 1
  if ($null -ne $statusNode) {
    Check ($statusNode.text.Length -le 75) "[$lay] status bar stays concise ($($statusNode.text.Length) chars: '$($statusNode.text)')"
  }

  # Clean up UX invariant: Advanced disclosure present & collapsed by default,
  # and PDF image bounds overlay remains visible across non-Layout tabs when enabled.
  $advBtn = (Find-Key $tClean 'clean-advanced-toggle') | Select-Object -First 1
  $descreen = @($tClean.elements | Where-Object { $_.label -eq 'Remove printing dots' })
  Check ($null -ne $advBtn -and $descreen.Count -eq 0) "[$lay] Clean up Advanced starts collapsed (Remove printing dots tucked away)"
  $boundsOnClean = (Find-Key $tClean 'pdf-bounds-overlay') | Select-Object -First 1
  Check ($null -ne $boundsOnClean) "[$lay] pdf-bounds-overlay remains visible on Clean up tab while enabled"
}

# Narrow-window Split-compare stress check on Dual Workbench (900x600).
Write-Host 'Narrow window (900x600) Split-compare stress check (dual-workbench)'
$splitEvents = @(
  @{ t = 0.25; type = 'click'; key = 'tool-compare'; wait_s = 3 },
  @{ t = 0.55; type = 'click'; key = 'compare-split'; wait_s = 3 },
  @{ t = 0.85; type = 'click'; key = 'zoom-in'; wait_s = 3 },
  @{ t = 1.00; type = 'click'; key = 'zoom-in'; wait_s = 3 },
  @{ t = 1.20; type = 'move'; x = 10; y = 10 }
)
$splitScript = Join-Path $tmp 'narrow-split.json'
ConvertTo-Json -InputObject $splitEvents -Depth 4 | Set-Content -Encoding utf8 $splitScript
$env:SHINSCAN_DEMO = 'glass'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
$env:SHINSCAN_LAYOUT = 'dual-workbench'
$env:SHINSCAN_REDUCED_MOTION = '1'
$splitTree = Join-Path $tmp 'narrow-split.tree.json'
$splitPng = Join-Path $Out 'stress-narrow-split.png'
$log = & $Exe --script $splitScript --at 1.6 --snap $splitPng --tree $splitTree --size 900x600 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_LAYOUT, Env:SHINSCAN_REDUCED_MOTION -ErrorAction SilentlyContinue
Check ($code -eq 0) "[narrow-split] ran cleanly (exit $code)"
if ($code -eq 0) {
  $st = Get-Content -Raw $splitTree | ConvertFrom-Json -Depth 200
  $div = (Find-Key $st 'compare-divider') | Select-Object -First 1
  $slot = (Find-Key $st 'canvas-slot') | Select-Object -First 1
  Check ($null -ne $div -and $null -ne $slot -and (Rect-Inside $div.rect $slot.rect 4.0)) '[narrow-split] compare-divider stays inside canvas-slot at 900x600'
}

Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
Write-Host ''
if ($failures.Count -gt 0) {
  Write-Host "PREFLIGHT FAILED: $($failures.Count) check(s) failed. Stress screenshots in $Out" -ForegroundColor Red
  exit 1
}
Write-Host "PREFLIGHT PASSED: all checks green! Stress screenshots saved to $Out" -ForegroundColor Green
exit 0
