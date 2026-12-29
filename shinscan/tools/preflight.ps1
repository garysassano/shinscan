<#
.SYNOPSIS
  Automated preflight verification gate for ShinScan.

.DESCRIPTION
  Catches geometry/clipping regressions, image-pipeline regressions, startup-loading regressions,
  and UX bloat BEFORE handing a build to the user:
    1. Static release sanity checks (GUI subsystem / no console popup, dxcompiler.dll).
    2. Full Rust unit + pipeline tests (paired do-no-harm filter tests, tilted receipt detection
       & upright orientation, staple removal, prefs round-trip, state invariants).
    3. Page-state isolation suite (ui-page-state.ps1 across all 5 sections & 2 pages).
    4. All 3 inspector styles (Accordion / Tabs / Rail):
       - Zoomed A3 Embed + Red PDF Bounds + diagonal pan: mathematically asserts from --tree JSON
         that embed-sheet and pdf-bounds-overlay NEVER paint outside canvas-slot.
       - Asserts recipe-panel never overlaps canvas-stage.
       - Asserts the top bar height, canvas, page list and canvas tools are identical in all three styles.
       - Asserts tool-bounds lives on the canvas toolbar and remains visible on Clean up.
       - Asserts concise status bar (<= 75 chars) and Clean up Advanced collapsed by default.
    5. Startup loading silhouette checks (SHINSCAN_DEMO=loading), and nothing moves while looking again for a scanner (=none).
    6. Narrow-window (900x600) before/after & minimum-window (720x500) sanity checks.
    7. ExportDialog end-to-end flow (scope toggle, format/DPI/encoding matrix, disabled states,
       Escape cleanup, real file export) and Light-theme visual check.
    8. A real window with several pages comes to rest (no endless repainting, which snapshots
       can't show), and no picture is of Rune's GPU-only kind, which can cause it.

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
foreach ($test in 'ui-test.ps1', 'ui-resize-test.ps1') {
  # Their own lines only when something is wrong.
  $said = & pwsh -NoProfile -File (Join-Path $PSScriptRoot $test) -Exe $Exe 2>&1 | ForEach-Object { "$_" }
  $passed = $LASTEXITCODE -eq 0
  if (!$passed) { $said | Where-Object { $_ -notlike '  ok *' } | Out-Host }
  Check $passed "$test passed"
}

Write-Host '=== 4. Inspector Style Matrix ==='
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

$matrix = @('accordion', 'tabs', 'rail')

$headerRects = [ordered]@{}
foreach ($tag in $matrix) {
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
  $env:SHINSCAN_INSPECTOR = $tag
  $env:SHINSCAN_REDUCED_MOTION = '1'
  # Changing paper size queues a worker render. Give it wall time before testing sheet geometry.
  $log = & $Exe --script $script --realtime --at 2.7 --snap $png --tree $treeBase --tree-at 2.7,3.5 --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
  $code = $LASTEXITCODE
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_REDUCED_MOTION -ErrorAction SilentlyContinue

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
  $header = (Find-Key $tZoom 'top-header') | Select-Object -First 1
  $toolsBar = (Find-Key $tZoom 'canvas-tools') | Select-Object -First 1
  $pagesCol = (Find-Key $tZoom 'pages-panel') | Select-Object -First 1
  $headerRects[$tag] = if ($header -and $stage -and $toolsBar -and $pagesCol) {
    ($header, $stage, $toolsBar, $pagesCol | ForEach-Object { ($_.rect | ForEach-Object { [math]::Round($_, 1) }) -join ',' }) -join ' / '
  } else { 'missing' }
  if ($toolsBar -and $slot) {
    Check ((Rect-Inside $toolsBar.rect $stage.rect 0.5)) "[$tag] canvas tools stay inside the canvas"
    $picture = (Find-Key $tZoom 'image') | Select-Object -First 1
    Check ($null -ne $picture -and (Rect-Disjoint $picture.rect $toolsBar.rect 0.5)) "[$tag] canvas tools never cover the page"
  }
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

# Switching the adjustments panel in Settings must not move the canvas, the tools or the pages.
$distinct = @($headerRects.Values | Select-Object -Unique)
Check ($headerRects.Count -eq $matrix.Count -and $distinct.Count -eq 1 -and $distinct[0] -ne 'missing') "top bar, canvas, canvas tools and page list are identical in all layouts ($($distinct -join ' | '))"

Write-Host '=== 5. Startup Loading Silhouette Checks ==='
$env:SHINSCAN_DEMO = 'loading'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
$env:SHINSCAN_INSPECTOR = 'accordion'
$loadTree = Join-Path $tmp "loading.tree.json"
$loadPng = Join-Path $Out "stress-startup.png"
$log = & $Exe --at 0.4 --snap $loadPng --tree $loadTree --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR -ErrorAction SilentlyContinue
Check ($code -eq 0) "[startup] rendered cleanly (exit $code)"
if ($code -eq 0) {
  $lt = Get-Content -Raw $loadTree | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $lt "startup"
  Check ($null -ne ((Find-Key $lt 'loading-silhouette') | Select-Object -First 1)) "[startup] canvas loading silhouette shown"
  Check ($null -ne ((Find-Key $lt 'scanner-loading') | Select-Object -First 1)) "[startup] scanner connecting pill shown"
  Check ($null -ne ((Find-Key $lt 'capture-skeleton') | Select-Object -First 1)) "[startup] capture control skeletons shown"
}

# Looking again after finding no scanner changes the button only; nothing on the screen moves.
$again = [ordered]@{}
foreach ($step in @(@{ tag = 'none'; at = 0.4 }, @{ tag = 'looking'; at = 0.7 }, @{ tag = 'none-again'; at = 2.2 })) {
  $tag = $step.tag
  $events = @(if ($tag -eq 'none') { @{ t = 0.1; type = 'move'; x = 10; y = 10 } } else { @{ t = 0.4; type = 'click'; key = 'look-again'; wait_s = 3 } })
  $script = Join-Path $tmp "$tag.json"
  ConvertTo-Json -InputObject $events -Depth 4 | Set-Content -Encoding utf8 $script
  $env:SHINSCAN_DEMO = 'none'
  $env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
  $env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
  $tree = Join-Path $tmp "$tag.tree.json"
  $log = & $Exe --script $script --realtime --at $step.at --snap (Join-Path $Out "stress-scanner-$tag.png") --tree $tree --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
  $code = $LASTEXITCODE
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR -ErrorAction SilentlyContinue
  Check ($code -eq 0) "[scanner $tag] rendered cleanly (exit $code)"
  if ($code -ne 0) { continue }
  $st = Get-Content -Raw $tree | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $st "scanner $tag"
  $busy = $null -ne ((Find-Key $st 'scanner-loading') | Select-Object -First 1)
  Check ($busy -eq ($tag -eq 'looking')) "[scanner $tag] searching: $busy"
  $again[$tag] = (@('first-scan', 'look-again', 'first-scan-open') | ForEach-Object { ((Find-Key $st $_) | Select-Object -First 1).rect -join ',' }) -join ' | '
}
Check ($again.Count -eq 3 -and $again['none'] -notmatch '^ \||\| \||\| $' -and @($again.Values | Select-Object -Unique).Count -eq 1) "looking again for a scanner moves nothing ($($again['none']))"

Write-Host '=== 6. Narrow (900x600) Before/After & Minimum (720x500) Window Checks ==='
$beforeEvents = @(
  @{ t = 0.10; type = 'click'; key = 'ws-clean'; wait_s = 3 },
  @{ t = 0.20; type = 'click'; key = 'page.clean'; wait_s = 3 },
  @{ t = 0.90; type = 'click'; key = 'zoom-in'; wait_s = 3 },
  @{ t = 1.10; type = 'click'; key = 'look-before'; wait_s = 3 },
  @{ t = 1.30; type = 'click'; key = 'look-split'; wait_s = 3 },
  @{ t = 1.50; type = 'move'; x = 10; y = 10 }
)
$beforeScript = Join-Path $tmp 'narrow-before.json'
ConvertTo-Json -InputObject $beforeEvents -Depth 4 | Set-Content -Encoding utf8 $beforeScript
$env:SHINSCAN_DEMO = 'glass'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
$env:SHINSCAN_INSPECTOR = 'tabs'
$env:SHINSCAN_REDUCED_MOTION = '1'
$beforeTree = Join-Path $tmp 'narrow-before.tree.json'
$beforePng = Join-Path $Out 'stress-narrow-before.png'
$log = & $Exe --script $beforeScript --realtime --at 4 --snap $beforePng --tree $beforeTree --size 900x600 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_REDUCED_MOTION -ErrorAction SilentlyContinue
Check ($code -eq 0) "[narrow-before] ran cleanly (exit $code)"
if ($code -eq 0) {
  $st = Get-Content -Raw $beforeTree | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $st 'narrow-before'
  Check ($null -ne ((Find-Key $st 'before-badge') | Select-Object -First 1)) '[narrow-before] the page before its changes is shown and labeled at 900x600'
  Check ($null -ne ((Find-Key $st 'after-badge') | Select-Object -First 1) -and $null -ne ((Find-Key $st 'look-divider') | Select-Object -First 1)) '[narrow-before] Split shows both sides with the divider at 900x600'
  $slot = (Find-Key $st 'canvas-slot') | Select-Object -First 1
  $tools = (Find-Key $st 'canvas-tools') | Select-Object -First 1
  Check ($null -ne $slot -and $null -ne $tools -and (Rect-Inside $tools.rect $slot.rect 4.0)) '[narrow-before] canvas tools stay inside canvas-slot at 900x600'
}

# Minimum window size (720x500) sanity check
$env:SHINSCAN_DEMO = 'glass'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
$env:SHINSCAN_INSPECTOR = 'accordion'
$minTree = Join-Path $tmp 'min-win.tree.json'
$minPng = Join-Path $Out 'stress-min-720x500.png'
$log = & $Exe --at 0.5 --snap $minPng --tree $minTree --size 720x500 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR -ErrorAction SilentlyContinue
Check ($code -eq 0) "[min-720x500] ran cleanly (exit $code)"
if ($code -eq 0) {
  $mt = Get-Content -Raw $minTree | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $mt 'min-720x500'
  $win = (Find-Key $mt 'kit-root') | Select-Object -First 1
  $bar = (Find-Key $mt 'status-bar') | Select-Object -First 1
  $zin = (Find-Key $mt 'zoom-in') | Select-Object -First 1
  $gear = (Find-Key $mt 'settings-trigger') | Select-Object -First 1
  $mstage = (Find-Key $mt 'canvas-stage') | Select-Object -First 1
  $mslot = (Find-Key $mt 'canvas-slot') | Select-Object -First 1
  $mtools = (Find-Key $mt 'canvas-tools') | Select-Object -First 1
  Check ($null -ne $win -and $null -ne $bar -and (Rect-Inside $bar.rect $win.rect 0.5)) '[min-720x500] status bar fits inside 720x500'
  Check ($null -ne $zin -and $null -ne $mtools -and (Rect-Inside $zin.rect $mtools.rect 0.5) -and (Rect-Inside $mtools.rect $mstage.rect 0.5)) '[min-720x500] canvas tools & zoom fit cleanly inside the canvas'
  Check ($null -ne $mslot -and $mslot.rect[2] -ge 260 -and $mslot.rect[3] -ge 220) "[min-720x500] canvas-slot stays usable ($([math]::Round($mslot.rect[2]))x$([math]::Round($mslot.rect[3])))"
  Check ($null -ne $win -and $null -ne $gear -and (Rect-Inside $gear.rect $win.rect 2.0)) '[min-720x500] Settings gear stays inside window at 720x500'
}

Write-Host '=== 7. Export Dialog Flow & Light Theme Checks ==='
$exportOut = Join-Path $tmp 'preflight-export.png'
$exportEvents = @(
  @{ t = 0.30; type = 'click'; key = 'duplicate-page'; wait_s = 3 },
  @{ t = 0.65; type = 'click'; key = 'export'; wait_s = 3 },

  # t=1.20 -> snapshot 0: default PDF, All 2 pages, three qualities
  @{ t = 1.40; type = 'click'; key = 'export-scope-page'; wait_s = 3 },
  @{ t = 1.65; type = 'click'; key = 'export-fmt-jpeg'; wait_s = 3 },
  # t=1.95 -> snapshot 1: single page, JPEG, still in the best quality
  @{ t = 2.10; type = 'click'; key = 'export-fmt-png'; wait_s = 3 },
  @{ t = 2.25; type = 'click'; key = 'export-exact-open'; wait_s = 3 },
  @{ t = 2.45; type = 'click'; key = 'export-dpi-300'; wait_s = 3 },
  @{ t = 2.65; type = 'click'; key = 'export-enc-gray8'; wait_s = 3 },
  # t=2.95 -> snapshot 2: PNG, 300 dpi, Gray, exact choices open + dark dialog screenshot
  @{ t = 3.20; type = 'key'; name = 'Escape' },
  # t=3.50 -> snapshot 3: dialog closed cleanly via Escape
  @{ t = 3.75; type = 'click'; key = 'export'; wait_s = 3 },
  @{ t = 4.00; type = 'click'; key = 'export-scope-page'; wait_s = 3 },
  @{ t = 4.30; type = 'click'; key = 'export-continue'; wait_s = 3 }
  # t=5.50 -> snapshot 4: dialog closed and exported PNG written to SHINSCAN_EXPORT_DEST
)
$exportScript = Join-Path $tmp 'export-dialog.json'
ConvertTo-Json -InputObject $exportEvents -Depth 4 | Set-Content -Encoding utf8 $exportScript
$exportTree = Join-Path $tmp 'export-dialog.tree.json'
$exportPng = Join-Path $Out 'stress-export-dialog-dark.png'
$env:SHINSCAN_DEMO = 'glass'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs-export'
$env:SHINSCAN_INSPECTOR = 'tabs'
$env:SHINSCAN_REDUCED_MOTION = '1'
$env:SHINSCAN_EXPORT_DEST = $exportOut
$log = & $Exe --script $exportScript --realtime --at 2.95 --snap $exportPng --tree $exportTree --tree-at 1.2,1.95,2.95,3.5,5.5 --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_DPI, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_REDUCED_MOTION, Env:SHINSCAN_EXPORT_DEST -ErrorAction SilentlyContinue
Check ($code -eq 0) "[export-dialog] replay exited cleanly (exit $code)"
if ($code -ne 0) {
  $log | Select-Object -Last 10 | ForEach-Object { Write-Host "       $_" }
} else {
  Check ((Test-Path $exportPng) -and (Get-Item $exportPng).Length -gt 10000) '[export-dialog] dark screenshot written'
  $e0 = Get-Content -Raw (Join-Path $tmp 'export-dialog.tree.0.json') | ConvertFrom-Json -Depth 200
  $e1 = Get-Content -Raw (Join-Path $tmp 'export-dialog.tree.1.json') | ConvertFrom-Json -Depth 200
  $e2 = Get-Content -Raw (Join-Path $tmp 'export-dialog.tree.2.json') | ConvertFrom-Json -Depth 200
  $e3 = Get-Content -Raw (Join-Path $tmp 'export-dialog.tree.3.json') | ConvertFrom-Json -Depth 200
  $e4 = Get-Content -Raw (Join-Path $tmp 'export-dialog.tree.4.json') | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $e0 'export-pdf'
  Check-TreeWarnings $e1 'export-jpeg'
  Check-TreeWarnings $e2 'export-png'
  Check-TreeWarnings $e3 'export-esc'
  Check-TreeWarnings $e4 'export-saved'

  $continue0 = (Find-Key $e0 'export-continue') | Select-Object -First 1
  $scopeAll = (Find-Key $e0 'export-scope-all') | Select-Object -First 1
  $scopePage = (Find-Key $e0 'export-scope-page') | Select-Object -First 1
  $SumText = { param($t) (@($t.elements | Where-Object { $_.path -like '*/export-summary/*' -and $_.text }) | ForEach-Object { $_.text }) -join ' | ' }
  $sum0 = & $SumText $e0
  Check ($null -ne $continue0 -and $null -ne $scopeAll -and $null -ne $scopePage) '[export-dialog] opened with multi-page scope controls'
  Check ($sum0 -like '*.pdf | 2 pages*') "[export-dialog] default summary shows one PDF with 2 pages ($sum0)"
  $cards = @('original', 'small', 'smallest' | ForEach-Object { (Find-Key $e0 "export-quality-$_") | Select-Object -First 1 })
  Check ($cards.Count -eq 3 -and !(Find-Key $e0 'export-exact')) '[export-dialog] three quality choices, exact settings closed'

  $sum1 = & $SumText $e1
  Check ($sum1 -like '*-p*.jpg | 1 page*') "[export-dialog] single-page JPEG scope updates summary ($sum1)"

  $sum2 = & $SumText $e2
  Check ($sum2 -like '*.png | 1 page*, grayscale') "[export-dialog] PNG + Grayscale updates summary ($sum2)"
  $offered = @($e2.elements | Where-Object { $_.path -match '/export-enc-[a-z0-9]+$' }).Count
  Check ($offered -eq 6) "[export-dialog] PNG offers all six ways to store color ($offered)"
  $dlg = (Find-Key $e2 'export-body') | Select-Object -First 1
  $rows = (Find-Key $e2 'export-exact') | Select-Object -First 1
  $save0 = (Find-Key $e0 'export-change') | Select-Object -First 1
  $save = (Find-Key $e2 'export-change') | Select-Object -First 1
  Check ($null -ne $dlg -and $null -ne $rows -and (Rect-Inside $rows.rect $dlg.rect 0.5)) '[export-dialog] all advanced settings in view without scrolling'
  Check ($null -ne $save0 -and $null -ne $save -and "$($save0.rect)" -eq "$($save.rect)") '[export-dialog] the folder stays in place when Advanced opens'

  Check (((Find-Key $e3 'export-continue').Count) -eq 0) '[export-dialog] Escape closes dialog cleanly'
  Check (((Find-Key $e4 'export-continue').Count) -eq 0) '[export-dialog] Continue closes dialog cleanly'
  Check ((Test-Path $exportOut) -and (Get-Item $exportOut).Length -gt 10000) "[export-dialog] end-to-end save wrote exported PNG ($(if (Test-Path $exportOut) { (Get-Item $exportOut).Length } else { 0 }) bytes)"
}

# Reopen the actual files with an independent Windows decoder. PNG IHDR
# bytes 24 and 25 specify sample depth and color type before GDI+ conversion.
Add-Type -AssemblyName System.Drawing
function Test-GrayExport([string]$path, [int]$width, [int]$height, [int]$dpi) {
  Check (Test-Path -LiteralPath $path) "[export-dialog] $dpi dpi output exists"
  if (!(Test-Path -LiteralPath $path)) { return }
  $header = [IO.File]::ReadAllBytes($path)
  Check ($header[24] -eq 8 -and $header[25] -eq 0) "[export-dialog] $dpi dpi PNG is single-channel Gray 8"
  $bitmap = [Drawing.Bitmap]::new($path)
  try {
    Check ($bitmap.Width -eq $width -and $bitmap.Height -eq $height) "[export-dialog] $dpi dpi dimensions are $width x $height"
    Check ([Math]::Abs($bitmap.HorizontalResolution - $dpi) -lt 0.05 -and [Math]::Abs($bitmap.VerticalResolution - $dpi) -lt 0.05) "[export-dialog] both output axes are $dpi dpi"
    Check ($bitmap.GetPixel(0,0).A -eq 255) "[export-dialog] $dpi dpi pixels decode"
  } finally { $bitmap.Dispose() }
}
Test-GrayExport $exportOut 1276 1754 150

# A separate 600 dpi input with a real density header exercises downsampling.
$fixture = Join-Path $tmp 'source600.png'
$bitmap = [Drawing.Bitmap]::new(600,400,[Drawing.Imaging.PixelFormat]::Format24bppRgb)
try {
  $bitmap.SetResolution(600,600)
  $g = [Drawing.Graphics]::FromImage($bitmap)
  try {
    $g.Clear([Drawing.Color]::White)
    $g.FillRectangle([Drawing.Brushes]::Black,100,100,400,200)
  } finally { $g.Dispose() }
  $bitmap.Save($fixture,[Drawing.Imaging.ImageFormat]::Png)
} finally { $bitmap.Dispose() }
$downsampled = Join-Path $tmp 'export300.png'
$env:SHINSCAN_DEMO = $fixture
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs-downsample'
$env:SHINSCAN_INSPECTOR = 'tabs'
$env:SHINSCAN_REDUCED_MOTION = '1'
$env:SHINSCAN_EXPORT_DEST = $downsampled
try {
  $log = & $Exe --script $exportScript --realtime --at 5.5 --tree (Join-Path $tmp 'downsample.tree.json') --size 1366x768 --scale 1 --theme dark --text-scale 1 2>&1 | ForEach-Object { $_ }
  Check ($LASTEXITCODE -eq 0) '[export-dialog] 600 to 300 dpi replay exited cleanly'
  Test-GrayExport $downsampled 300 200 300
} finally {
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR, Env:SHINSCAN_REDUCED_MOTION, Env:SHINSCAN_EXPORT_DEST -ErrorAction SilentlyContinue
}

# Light theme visual & warning check
$lightTree = Join-Path $tmp 'light-theme.tree.json'
$lightPng = Join-Path $Out 'stress-light-theme.png'
$env:SHINSCAN_DEMO = 'glass'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs-light'
$env:SHINSCAN_INSPECTOR = 'accordion'
$log = & $Exe --at 0.5 --snap $lightPng --tree $lightTree --size 1366x768 --scale 1 --theme light --text-scale 1 2>&1 | ForEach-Object { $_ }
$code = $LASTEXITCODE
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_INSPECTOR -ErrorAction SilentlyContinue
Check ($code -eq 0) "[light-theme] ran cleanly (exit $code)"
if ($code -eq 0) {
  $lt = Get-Content -Raw $lightTree | ConvertFrom-Json -Depth 200
  Check-TreeWarnings $lt 'light-theme'
  Check ((Test-Path $lightPng) -and (Get-Item $lightPng).Length -gt 10000) '[light-theme] screenshot written'
}

Write-Host '=== 8. Idle Window Check ==='
$gpuOnly = @(Get-ChildItem (Join-Path $workspace 'app\src') -Recurse -Filter *.rs | Select-String -Pattern 'from_rgba_gpu_only|set_(shared_)?gpu_only')
Check ($gpuOnly.Count -eq 0) '[idle] no GPU-only pictures, which Rune asks for again without end while the window is covered'
$idlePages = @(1..8 | ForEach-Object {
  $file = Join-Path $tmp "idle$_.png"
  $bmp = [Drawing.Bitmap]::new(674, 425)
  $g = [Drawing.Graphics]::FromImage($bmp)
  $g.Clear([Drawing.Color]::FromArgb(40 * ($_ % 5) + 40, 120, 170))
  $g.Dispose(); $bmp.SetResolution(200, 200); $bmp.Save($file); $bmp.Dispose()
  $file
})
$env:SHINSCAN_DEMO = $idlePages -join ';'
$env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
$env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs-idle'
New-Item -ItemType Directory -Force $env:RUNE_PREFS_DIR | Out-Null
$window = Start-Process -FilePath $Exe -PassThru
Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR -ErrorAction SilentlyContinue
try {
  Start-Sleep 7
  $window.Refresh(); $before = $window.TotalProcessorTime.TotalSeconds
  Start-Sleep 3
  $window.Refresh(); $busy = $window.TotalProcessorTime.TotalSeconds - $before
  Check (-not $window.HasExited -and $busy -lt 0.6) "[idle] a window with 8 pages comes to rest ($([math]::Round($busy, 2)) s of work in 3 s)"
} finally {
  if (-not $window.HasExited) { Stop-Process -Id $window.Id -Confirm:$false; $window.WaitForExit(3000) | Out-Null }
}

Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
Write-Host ''
if ($failures.Count -gt 0) {
  Write-Host "PREFLIGHT FAILED: $($failures.Count) check(s) failed. Stress screenshots in $Out" -ForegroundColor Red
  exit 1
}
Write-Host "PREFLIGHT PASSED: all checks green! Stress screenshots saved to $Out" -ForegroundColor Green
exit 0
