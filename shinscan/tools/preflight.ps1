<#
.SYNOPSIS
  Automated preflight verification gate for ShinScan.

.DESCRIPTION
  Catches geometry/clipping regressions, image-pipeline regressions, startup-loading regressions,
  and UX bloat BEFORE handing a build to the user:
    1. Static release sanity checks (GUI subsystem / no console popup, dxcompiler.dll).
    2. Full Rust unit + pipeline tests (paired do-no-harm filter tests, tilted receipt detection
       & upright orientation, staple removal, prefs round-trip, state invariants).
    3. Page-state isolation suite (ui-page-state.ps1 across all 6 workspaces & 2 pages).
    4. All 6 unified shell combinations (Accordion / Tabs / Rail x Top bar / Left dock):
       - Zoomed A3 Embed + Red PDF Bounds + diagonal pan: mathematically asserts from --tree JSON
         that embed-sheet and pdf-bounds-overlay NEVER paint outside canvas-slot.
       - Asserts left-dock and recipe-panel never overlap canvas-stage.
       - Asserts tool-bounds lives on the canvas toolbar and remains visible on Clean up.
       - Asserts concise status bar (<= 75 chars) and Clean up Advanced collapsed by default.
    5. Startup loading silhouette checks (SHINSCAN_DEMO=loading in TopBar and LeftDock).
    6. Narrow-window (900x600) Split-compare & minimum-window (720x500) sanity checks.

.EXAMPLE
  pwsh -File shinscan\tools\preflight.ps1
  pwsh -File shinscan\tools\preflight.ps1 -SkipCargo
#>
param(
  [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) 'ShinScan-preflight'),
  [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\shinscan.exe'),
  [switch]$SkipCargo
)

$ErrorActionPreference = 'Stop'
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
    Check ($tcode -eq 0) 'cargo test (shinscan + shinscan-image, incl. paired filter, prefs & tilted receipt tests)'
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

Write-Host '=== 3. Per-Page State Isolation Suite ==='
& pwsh -File (Join-Path $PSScriptRoot 'ui-page-state.ps1')
Check ($LASTEXITCODE -eq 0) 'ui-page-state.ps1 passed'

Write-Host '=== 4. Unified Shell Matrix (3 Inspector Styles x 2 Capture Placements) ==='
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

function Check-TreeWarnings($tree, [string]$label) {
  $w = @($tree.warnings | Where-Object { $_ })
  Check ($w.Count -eq 0) "[$label] zero Rune layout/key warnings ($($w.Count))"
  foreach ($msg in $w) {
    Write-Host "       warning: $msg" -ForegroundColor Yellow
  }
}

$matrix = @(
  @{ Name = 'accordion-top';  Inspector = 'accordion'; Capture = 'top'  },
  @{ Name = 'accordion-dock'; Inspector = 'accordion'; Capture = 'dock' },
  @{ Name = 'tabs-top';       Inspector = 'tabs';      Capture = 'top'  },
  @{ Name = 'tabs-dock';      Inspector = 'tabs';      Capture = 'dock' },
  @{ Name = 'rail-top';       Inspector = 'rail';      Capture = 'top'  },
  @{ Name = 'rail-dock';      Inspector = 'rail';      Capture = 'dock' }
)

foreach ($m in $matrix) {
  $tag = $m.Name
  Write-Host "Mode: $tag"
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
  $script = Join-Path $tmp "$tag.json"
  ConvertTo-Json -InputObject $events -Depth 4 | Set-Content -Encoding utf8 $script
  $png = Join-Path $Out "stress-$tag-zoom.png"
  $treeBase = Join-Path $tmp "$tag.tree.json"

  $env:SHINSCAN_DEMO = 'glass'
  $env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
  $env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
  $env:SHINSCAN_INSPECTOR = $m.Inspector
  $env:SHINSCAN_CAPTURE = $m.Capture
  $env:SHINSCAN_REDUCED_MOTION = '1'
  # Changing paper size queues a worker render. Give it wall time before testing sheet geometry.
  $log = & $Exe --script $script --realtime --at 2.7 --snap $png --tree $treeBase --tree-at 2.7,3.5 --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
  $code = $LASTEXITCODE
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_CAPTURE, Env:SHINSCAN_REDUCED_MOTION -ErrorAction SilentlyContinue

  Check ($code -eq 0) "[$tag] stress replay exited cleanly (exit $code)"
  if ($code -ne 0) {
    $log | Select-Object -Last 10 | ForEach-Object { Write-Host "       $_" }
    continue
  }
  Check ((Test-Path $png) -and (Get-Item $png).Length -gt 10000) "[$tag] zoomed stress screenshot written"

  $tZoom = Get-Content -Raw (Join-Path $tmp "$tag.tree.0.json") | ConvertFrom-Json -Depth 200
  $tClean = Get-Content -Raw (Join-Path $tmp "$tag.tree.1.json") | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $tZoom "$tag-zoom"
  Check-TreeWarnings $tClean "$tag-clean"

  $slot = (Find-Key $tZoom 'canvas-slot') | Select-Object -First 1
  $stage = (Find-Key $tZoom 'canvas-stage') | Select-Object -First 1
  Check ($null -ne $slot -and $slot.rect[2] -ge 260 -and $slot.rect[3] -ge 220) "[$tag] canvas-slot stays usable ($(if ($slot) { "$([math]::Round($slot.rect[2]))x$([math]::Round($slot.rect[3]))" } else { 'missing' }))"

  $embedSheet = (Find-Key $tZoom 'embed-sheet') | Select-Object -First 1
  Check ($null -ne $embedSheet) "[$tag] A3 embed-sheet active at zoomed state"
  if ($null -ne $embedSheet -and $null -ne $slot) {
    Check (Rect-Inside $embedSheet.rect $slot.rect 2.0) "[$tag] embed-sheet stays clipped inside canvas-slot"
  }

  $boundsEl = (Find-Key $tZoom 'pdf-bounds-overlay') | Select-Object -First 1
  if ($null -ne $boundsEl -and $null -ne $slot) {
    Check (Rect-Inside $boundsEl.rect $slot.rect 2.0) "[$tag] pdf-bounds-overlay stays inside canvas-slot"
  }

  if ($null -ne $stage) {
    $leftDock = (Find-Key $tZoom 'left-dock') | Select-Object -First 1
    if ($null -ne $leftDock) {
      Check (Rect-Disjoint $leftDock.rect $stage.rect 2.0) "[$tag] left-dock does not overlap canvas-stage"
    }
    $recipe = (Find-Key $tZoom 'recipe-panel') | Select-Object -First 1
    if ($null -ne $recipe) {
      Check (Rect-Disjoint $recipe.rect $stage.rect 2.0) "[$tag] recipe-panel does not overlap canvas-stage"
    }
  }

  $boundsBtn = (Find-Key $tZoom 'tool-bounds') | Select-Object -First 1
  Check ($null -ne $boundsBtn) "[$tag] tool-bounds toggle is on the canvas toolbar"

  $statusNode = @($tZoom.elements | Where-Object { $_.path -like '*/status-bar/*' -and $_.text -like 'Page *' }) | Select-Object -First 1
  if ($null -ne $statusNode) {
    Check ($statusNode.text.Length -le 75) "[$tag] status bar stays concise ($($statusNode.text.Length) chars)"
  }

  $advBtn = (Find-Key $tClean 'clean-advanced-toggle') | Select-Object -First 1
  $descreen = @($tClean.elements | Where-Object { $_.label -eq 'Remove printing dots' })
  Check ($null -ne $advBtn -and $descreen.Count -eq 0) "[$tag] Clean up Advanced starts collapsed"
  $boundsOnClean = (Find-Key $tClean 'pdf-bounds-overlay') | Select-Object -First 1
  Check ($null -ne $boundsOnClean) "[$tag] pdf-bounds-overlay remains visible on Clean up tab"
}

Write-Host '=== 5. Startup Loading Silhouette Checks ==='
foreach ($cap in 'top', 'dock') {
  $env:SHINSCAN_DEMO = 'loading'
  $env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
  $env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
  $env:SHINSCAN_INSPECTOR = 'accordion'
  $env:SHINSCAN_CAPTURE = $cap
  $loadTree = Join-Path $tmp "loading-$cap.tree.json"
  $loadPng = Join-Path $Out "stress-startup-$cap.png"
  $log = & $Exe --at 0.4 --snap $loadPng --tree $loadTree --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
  $code = $LASTEXITCODE
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_CAPTURE -ErrorAction SilentlyContinue
  Check ($code -eq 0) "[startup-$cap] rendered cleanly (exit $code)"
  if ($code -eq 0) {
    $lt = Get-Content -Raw $loadTree | ConvertFrom-Json -Depth 200
    Check-TreeWarnings $lt "startup-$cap"
    Check ($null -ne ((Find-Key $lt 'loading-silhouette') | Select-Object -First 1)) "[startup-$cap] canvas loading silhouette shown"
    Check ($null -ne ((Find-Key $lt 'scanner-loading') | Select-Object -First 1)) "[startup-$cap] scanner connecting pill shown"
    Check ($null -ne ((Find-Key $lt 'capture-skeleton') | Select-Object -First 1)) "[startup-$cap] capture control skeletons shown"
  }
}

Write-Host '=== 6. Narrow (900x600) Split-Compare & Minimum (720x500) Window Checks ==='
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
$env:SHINSCAN_INSPECTOR = 'tabs'
$env:SHINSCAN_CAPTURE = 'dock'
$env:SHINSCAN_REDUCED_MOTION = '1'
$splitTree = Join-Path $tmp 'narrow-split.tree.json'
$splitPng = Join-Path $Out 'stress-narrow-split.png'
$log = & $Exe --script $splitScript --at 1.6 --snap $splitPng --tree $splitTree --size 900x600 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_CAPTURE, Env:SHINSCAN_REDUCED_MOTION -ErrorAction SilentlyContinue
Check ($code -eq 0) "[narrow-split] ran cleanly (exit $code)"
if ($code -eq 0) {
  $st = Get-Content -Raw $splitTree | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $st 'narrow-split'
  $div = (Find-Key $st 'compare-divider') | Select-Object -First 1
  $slot = (Find-Key $st 'canvas-slot') | Select-Object -First 1
  Check ($null -ne $div -and $null -ne $slot -and (Rect-Inside $div.rect $slot.rect 4.0)) '[narrow-split] compare-divider stays inside canvas-slot at 900x600'
}

# Minimum window size (720x500) sanity check
$env:SHINSCAN_DEMO = 'glass'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
$env:SHINSCAN_INSPECTOR = 'accordion'
$env:SHINSCAN_CAPTURE = 'top'
$minTree = Join-Path $tmp 'min-win.tree.json'
$minPng = Join-Path $Out 'stress-min-720x500.png'
$log = & $Exe --at 0.5 --snap $minPng --tree $minTree --size 720x500 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_CAPTURE -ErrorAction SilentlyContinue
Check ($code -eq 0) "[min-720x500] ran cleanly (exit $code)"
if ($code -eq 0) {
  $mt = Get-Content -Raw $minTree | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $mt 'min-720x500'
  $win = (Find-Key $mt 'kit-root') | Select-Object -First 1
  $bar = (Find-Key $mt 'status-bar') | Select-Object -First 1
  $zin = (Find-Key $mt 'zoom-in') | Select-Object -First 1
  $gear = (Find-Key $mt 'settings-trigger') | Select-Object -First 1
  Check ($null -ne $win -and $null -ne $bar -and $null -ne $zin -and (Rect-Inside $zin.rect $bar.rect 2.0)) '[min-720x500] status bar & zoom fit cleanly inside 720x500'
  Check ($null -ne $win -and $null -ne $gear -and (Rect-Inside $gear.rect $win.rect 2.0)) '[min-720x500] Settings gear stays inside window at 720x500'
}

Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
Write-Host ''
if ($failures.Count -gt 0) {
  Write-Host "PREFLIGHT FAILED: $($failures.Count) check(s) failed. Stress screenshots in $Out" -ForegroundColor Red
  exit 1
}
Write-Host "PREFLIGHT PASSED: all checks green! Stress screenshots saved to $Out" -ForegroundColor Green
exit 0
