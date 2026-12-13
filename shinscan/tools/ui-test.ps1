<#
.SYNOPSIS
  Scripted click-through of the real ShinScan app (header D): opens each workspace, saves a
  screenshot of it and checks the accessibility tree.

.DESCRIPTION
  Runs target/release/shinscan.exe headless with rune's tooling (--script, --snap, --tree), once
  per workspace, under SHINSCAN_DEMO=glass (the built-in test scanner's printed page already
  scanned). Preferences and the output folder are isolated in a temporary folder, so the
  user's saved settings (text size, theme, panel widths) never change the result.

  Each run presses the workspace's tab by its element key (ws-scan, ws-identify, ws-crop, ws-clean,
  ws-light; see app/src/workspace.rs), moves the pointer away (no tooltip in the picture), then
  writes <name>.png and <name>.tree.json to -Out and checks:
    - the top bar is a tab list of exactly Scan, Identify, Crop and rotate, Clean up, Light and color;
    - exactly one tab is selected, and it is the one pressed;
    - the right panel (region) and its first heading are named after that workspace;
    - Export is present exactly once, in the top bar, and is a button, not a tab;
    - nothing in the top bar is a before/after control (it belongs in the page view's bar);
    - Scan page is in the Scan workspace and only there;
    - header D sizes: Scan, the tabs and Export share one height (-ControlHeight), and the
      workspace bar is centred in the window;
    - one control that only that workspace has (page size, specks, histogram, scanner).

  Exit code 0 when every check passes, 1 otherwise. Build first:
    cargo build --release -j 6        (in shinscan/; dxcompiler.dll beside the exe)

.EXAMPLE
  pwsh shinscan/tools/ui-test.ps1
  pwsh shinscan/tools/ui-test.ps1 -Out C:\tmp\shots -Theme light
  pwsh shinscan/tools/ui-test.ps1 -Out C:\tmp\larger -Size 1100x720 -TextSize 1.3
#>
param(
  [string]$Out = (Join-Path $PSScriptRoot '..\..\docs\ui\app-screens'),
  [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\shinscan.exe'),
  [string]$Size = '1440x900',
  [ValidateSet('dark', 'light')][string]$Theme = 'dark',
  [double]$Scale = 1,
  [double]$TextSize = 1,
  # Header D's 32 logical points, scaled by the app's 1.15 base factor.
  [double]$ControlHeight = 36.8 * $TextSize
)

$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("shinscan-ui-test-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force (Join-Path $tmp 'prefs'), (Join-Path $tmp 'folder') | Out-Null
$W, $H = $Size -split 'x' | ForEach-Object { [double]$_ }

$workspaces = @(
  @{ File = '1-scan'; Key = 'ws-scan'; Name = 'Scan'; Only = @{ Role = 'combo-box'; Key = 'device-trigger' } },
  @{ File = '1b-identify'; Key = 'ws-identify'; Name = 'Identify'; Only = @{ Role = 'button'; Key = 'all-types' } },
  @{ File = '2-crop-and-rotate'; Key = 'ws-crop'; Name = 'Crop and rotate'; Only = @{ Key = 'page.straighten' } },
  @{ File = '3-clean-up'; Key = 'ws-clean'; Name = 'Clean up'; Only = @{ Name = 'Remove dust and specks' } },
  @{ File = '4-light-and-color'; Key = 'ws-light'; Name = 'Light and color'; Only = @{ Role = 'image'; NameLike = 'Histogram*' } },
  @{ File = '5-page-layout'; Key = 'ws-layout'; Name = 'Page layout'; Only = @{ Role = 'radio-group'; Name = 'Output size' } }
)
$tabNames = @('Scan', 'Identify', 'Crop and rotate', 'Clean up', 'Light and color', 'Page layout')

# --- tree helpers ------------------------------------------------------------------------------
function Get-Nodes($n) {
  if ($null -eq $n) { return }
  $n
  foreach ($c in @($n.children)) { if ($null -ne $c) { Get-Nodes $c } }
}
function Has-State($n, $s) { @($n.states) -contains $s }

function Get-HeaderBounds($tree) {
  # Measure the actual glyph boxes as well as the buttons surrounding them.
  $parts = @($tree.elements | Where-Object {
    $_.path -match '/(ws-(scan|identify|light|clean|crop|layout)|export)(/|$)' -and $_.role -in 'text','tab','button'
  })
  if ($parts.Count -ne 14) { return '' }
  return ($parts | ForEach-Object { "$($_.role) $($_.text) $($_.rect -join ',') $($_.scale)" }) -join '|'
}
$headerBounds = $null

function Test-PageSizeRow($tree, [string]$expected) {
  # A full-width wrapper can stretch the radio targets while a fixed-size indicator
  # paints at the wrong offset. Check the paint tree as well as accessible selection.
  $row = @($tree.elements | Where-Object { $_.path -like '*/size-shortcuts/*' })
  $cells = @($row | Where-Object role -eq 'radio' | Sort-Object { $_.rect[0] })
  $selected = @($cells | Where-Object itemSelected)
  if ($cells.Count -ne 3 -or $selected.Count -ne 1 -or $selected[0].label -ne $expected) { return $false }
  # A shared highlight lands on the exact radio bounds, including at larger text sizes.
  $paint = @($row | Where-Object key -eq 'indicator')
  if ($paint.Count -ne 1 -or $paint[0].fill -eq '#00000000' -or
      ($paint[0].rect -join ',') -ne ($selected[0].rect -join ',') -or
      @($cells | Where-Object fill -ne '#00000000').Count) { return $false }
  $edge = $cells[0].rect[0]
  foreach ($cell in $cells) {
    $label = $row | Where-Object { $_.path -eq "$($cell.path)/label" }
    if ($null -eq $label -or $label.text -ne $cell.label) { return $false }
    $x,$y,$w,$h = $cell.rect
    $tx,$ty,$tw,$th = $label.rect
    # Rune keeps the full accessible string even when the visible word ends in an ellipsis.
    if ($cell.label -eq 'No frame' -and $tw -lt (57 * $TextSize)) { return $false }
    if ([math]::Abs($x - $edge) -gt 0.1 -or [math]::Abs($w - $cells[0].rect[2]) -gt 0.1) { return $false }
    if ($tw -gt $w -or $th -gt $h -or [math]::Abs($tx + $tw/2 - $x - $w/2) -gt 0.6 -or
        [math]::Abs($ty + $th/2 - $y - $h/2) -gt 0.6) { return $false }
    $edge = $x + $w
  }
  return $true
}

$failures = [Collections.Generic.List[string]]::new()
function Check([bool]$ok, [string]$what) {
  if ($ok) { Write-Host "  ok   $what" } else { Write-Host "  FAIL $what" -ForegroundColor Red; $failures.Add($what) }
}

foreach ($ws in $workspaces) {
  Write-Host "$($ws.Name)"
  # Scan opens by default: go to another workspace first, so pressing Scan is really tested.
  $events = @()
  if ($ws.Key -eq 'ws-scan') { $events += @{ t = 0.2; type = 'click'; key = 'ws-light'; wait_s = 5 } }
  $events += @{ t = 0.4; type = 'click'; key = $ws.Key; wait_s = 5 }
  $events += @{ t = 0.6; type = 'move'; x = 4; y = $H - 4 }
  $times = '0.10,0.43,0.52,0.75'
  $sizes = @('A4', 'A5', 'No frame')
  if ($ws.Key -eq 'ws-layout') {
    # The archived screenshot remains at 1.5 s. Exercise the shortcuts, then pick Letter from the gallery.
    for ($i = 0; $i -lt $sizes.Count; $i++) {
      $events += @{ t = 2 + $i; type = 'click'; key = "segment$i" }
      $events += @{ t = 2.2 + $i; type = 'move'; x = 4; y = $H - 4 }
    }
    $events += @{ t = 5; type = 'click'; key = 'all-sizes' }
    $events += @{ t = 6; type = 'click'; key = 'sheet-2' }
    $events += @{ t = 7; type = 'click'; key = 'all-sizes' }
    $events += @{ t = 7.6; type = 'click'; key = 'formats-2' }
    $events += @{ t = 8.2; type = 'click'; key = 'formats-0' }
    $events += @{ t = 8.8; type = 'key'; name = 'Escape' }
    $times += ',2.7,3.7,4.7,5.7,6.7,7.4,8.0,8.6,9.2'
  }
  if ($ws.Key -eq 'ws-identify') {
    $steps = @('all-types','type-group-2','type-terminal','ws-layout','segment0','ws-identify','all-types','type-invoice','invoice-148','invoice-apply','ws-layout')
    for ($i = 0; $i -lt $steps.Count; $i++) {
      $events += @{ t = 2 + $i * 0.65; type = 'click'; key = $steps[$i] }
    }
    $times += ',2.4,3.05,3.7,4.35,5.2,5.65,6.3,6.95,7.6,8.25,8.9'
  }
  $script = Join-Path $tmp "$($ws.File).json"
  ConvertTo-Json -InputObject $events -Depth 4 | Set-Content -Encoding utf8 $script
  $png = Join-Path $Out "$($ws.File).png"
  $treeFile = Join-Path $Out "$($ws.File).tree.json"
  Remove-Item -ErrorAction SilentlyContinue $png, $treeFile

  $env:SHINSCAN_DEMO = 'glass'
  $env:SHINSCAN_TEXT_SIZE = $TextSize.ToString([Globalization.CultureInfo]::InvariantCulture)
  $env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
  $env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
  $env:SHINSCAN_REDUCED_MOTION = '0'
  $runTree = Join-Path $tmp "$($ws.File).tree.json"
  $log = & $Exe --script $script --at 1.5 --snap $png --tree $runTree --tree-at $times --size $Size --scale $Scale --theme $Theme --text-scale 1 2>&1 | ForEach-Object { $_ }
  $code = $LASTEXITCODE
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_REDUCED_MOTION, Env:SHINSCAN_TEXT_SIZE
  Check ($code -eq 0) "app ran (exit $code)"
  if ($code -ne 0) { $log | Select-Object -Last 15 | ForEach-Object { Write-Host "       $_" }; continue }
  Check ((Test-Path $png) -and (Get-Item $png).Length -gt 10000) "screenshot $($ws.File).png written"

  Copy-Item -LiteralPath $runTree -Destination $treeFile
  $tree = Get-Content -Raw $treeFile | ConvertFrom-Json -Depth 200
  $bounds = Get-HeaderBounds $tree
  if ($null -eq $headerBounds) { $headerBounds = $bounds }
  $stable = $bounds -ne '' -and $bounds -eq $headerBounds
  for ($i = 0; $i -lt 4; $i++) {
    $frame = Get-Content -Raw -LiteralPath (Join-Path $tmp "$($ws.File).tree.$i.json") | ConvertFrom-Json -Depth 200
    if ((Get-HeaderBounds $frame) -ne $headerBounds) { $stable = $false }
  }
  Check $stable 'workspace labels, tab bounds and Export stay fixed through press and release'
  $indicator = @($tree.elements | Where-Object key -eq 'workspace-indicator')
  $target = $tree.elements | Where-Object key -eq $ws.Key
  $painted = @($tree.elements | Where-Object { $_.role -eq 'tab' -and $_.fill -ne '#00000000' })
  Check ($indicator.Count -eq 1 -and $painted.Count -eq 0 -and $indicator[0].fill -ne '#00000000') 'one shared bubble behind five transparent tabs'
  Check (($indicator[0].rect -join ',') -eq ($target.rect -join ',')) 'bubble settles on both edges of the selected tab'
  $midFrame = Get-Content -Raw -LiteralPath (Join-Path $tmp "$($ws.File).tree.2.json") | ConvertFrom-Json -Depth 200
  $sliding = @($midFrame.elements | Where-Object key -eq 'workspace-indicator')
  Check ($sliding.Count -eq 1 -and $sliding[0].moving -and [math]::Abs($sliding[0].rect[0] - $target.rect[0]) -gt 1) 'bubble is travelling after the click'
  $ghosts = @($midFrame.elements | Where-Object { $_.path -like '*/recipe-panel/*' -and $_.exiting -and $_.text -and $_.opacity -gt 0 })
  Check ($ghosts.Count -eq 0) 'outgoing panel labels do not overlap incoming settings'
  $all = @(Get-Nodes $tree.accessibility)
  $bar = $all | Where-Object { $_.role -eq 'toolbar' -and $_.name -eq 'Workspaces' } | Select-Object -First 1
  Check ($null -ne $bar) 'top bar (toolbar "Workspaces") present'
  if ($null -eq $bar) { continue }
  $inBar = @(Get-Nodes $bar)
  $list = $inBar | Where-Object { $_.role -eq 'tab-list' } | Select-Object -First 1
  $tabs = @($inBar | Where-Object { $_.role -eq 'tab' })
  Check ($null -ne $list) 'workspace bar is a tab list'
  Check ((($tabs | ForEach-Object name) -join '|') -eq ($tabNames -join '|')) "tabs are $($tabNames -join ', ') (got: $(($tabs | ForEach-Object name) -join ', '))"
  $sel = @($tabs | Where-Object { Has-State $_ 'selected' })
  Check ($sel.Count -eq 1) "exactly one selected tab (got $($sel.Count))"
  Check ($sel.Count -eq 1 -and $sel[0].name -eq $ws.Name) "selected tab is $($ws.Name)"
  $unsel = @($tabs | Where-Object { Has-State $_ 'unselected' })
  Check ($unsel.Count -eq $tabs.Count - 1) 'the other tabs say unselected'

  $panel = $all | Where-Object { $_.key -eq 'recipe-panel' } | Select-Object -First 1
  Check ($null -ne $panel -and $panel.name -eq $ws.Name) "right panel is named $($ws.Name) (got $($panel.name))"
  $heading = @(Get-Nodes $panel) | Where-Object { $_.role -eq 'heading' } | Select-Object -First 1
  Check ($null -ne $heading -and $heading.name -eq $ws.Name) "panel heading is $($ws.Name) (got $($heading.name))"

  $exports = @($all | Where-Object { $_.name -eq 'Export' })
  Check ($exports.Count -eq 1) "Export present once (got $($exports.Count))"
  Check ($exports.Count -ge 1 -and $exports[0].role -eq 'button' -and @($inBar | Where-Object { $_.name -eq 'Export' }).Count -eq 1) 'Export is a button in the top bar'
  $ba = @($inBar | Where-Object { "$($_.name) $($_.description)" -match '(?i)before|after|original' })
  Check ($ba.Count -eq 0) "no before/after control in the top bar (got: $(($ba | ForEach-Object name) -join ', '))"

  $scanPage = @($all | Where-Object { $_.role -eq 'button' -and $_.name -match '^Scan pages?$' })
  $inPanel = @(Get-Nodes $panel | Where-Object { $_.role -eq 'button' -and $_.name -match '^Scan pages?$' })
  if ($ws.Name -eq 'Scan') {
    Check (!($tree.elements.key -contains 'all-types') -and !($tree.elements.key -contains 'all-sizes')) 'Capture has no page processing controls'
    Check (@($tree.elements.text -like 'Full flatbed*mm*').Count -eq 1) 'Capture uses the full flatbed'
    Check ($tree.elements.key -contains 'save-scan-preset') 'capture settings can be saved separately'
    Check (@($tree.elements | Where-Object { $_.key -eq 'refresh-scanners' -and $_.label -eq 'Refresh scanners' }).Count -eq 1) 'scanner refresh has a named control'
    Check ($scanPage.Count -eq 1 -and $inPanel.Count -eq 1) 'Scan page is in the Scan workspace'
  } else {
    Check ($scanPage.Count -eq 0) 'Scan page only in the Scan workspace'
  }

  if ($ws.Key -eq 'ws-identify') {
    $gallery,$rolls,$slip,$sheets,$framed,$again,$types,$invoice,$a5,$updated,$after = 4..14 | ForEach-Object {
      Get-Content -Raw -LiteralPath (Join-Path $tmp "$($ws.File).tree.$_.json") | ConvertFrom-Json -Depth 200
    }
    Check (($tree.elements.key -notcontains 'all-sizes') -and ($tree.elements.key -notcontains 'size-shortcuts') -and $tree.elements.text -contains 'Unspecified') 'Identify shows only input choices'
    Check (@($gallery.elements | Where-Object { $_.key -like 'type-*' -and $_.key -notlike 'type-group-*' }).Count -eq 14) 'All document types are present'
    Check (($rolls.elements.key -contains 'type-terminal') -and ($rolls.elements.key -contains 'type-store') -and !($rolls.elements.key -contains 'type-invoice')) 'Receipts filter shows the two roll formats'
    Check (($slip.elements.text -contains 'Payment slip') -and (Test-PageSizeRow $sheets 'No frame')) 'Narrow receipt keeps its measured length'
    Check (($again.elements.text -contains 'Payment slip') -and (Test-PageSizeRow $framed 'A4')) 'Choosing output size keeps document type'
    Check (($invoice.elements.key -contains 'invoice-field-0') -and ($invoice.elements.key -contains 'invoice-field-1')) 'Invoice width and height are editable'
    Check (($updated.elements.text -contains '148 × 210 mm') -and (Test-PageSizeRow $after 'A4')) 'A5 invoice and A4 output remain independent'
  }
  $pages = $all | Where-Object key -eq 'pages-panel'
  $canvas = $all | Where-Object key -eq 'image' | Select-Object -First 1
  Check ($null -ne $pages -and $null -ne $canvas -and $pages.bounds[1] -ge ($canvas.bounds[1] + $canvas.bounds[3] - 1)) 'page strip is below the document by default'
  $boundsBtn = @($all | Where-Object key -eq 'tool-bounds')
  Check ($boundsBtn.Count -eq 1) 'Show image bounds toggle is on the canvas toolbar'
  if ($ws.Key -eq 'ws-crop') {
    Check (($tree.elements.key -contains 'input-extent') -and ($tree.elements.key -notcontains 'size-shortcuts')) 'Crop and rotate owns input & item geometry, not output sheet'
  }
  if ($ws.Key -eq 'ws-layout') {
    Check ($tree.elements.text -contains 'Output size') 'Page layout owns Output size'
    Check (Test-PageSizeRow $tree 'No frame') 'No frame starts centered on its highlight'
    Check (($tree.elements.key -contains 'custom-size') -and ($tree.elements.key -contains 'all-sizes')) 'Presets and Custom are both available'
    Check (($tree.elements.key -notcontains 'show-bounds') -and ($tree.elements.key -contains 'tool-bounds')) 'Show image bounds lives on canvas toolbar, not inside Page layout'
    for ($i = 0; $i -lt $sizes.Count; $i++) {
      $sample = Join-Path $tmp "$($ws.File).tree.$($i+4).json"
      $state = Get-Content -Raw -LiteralPath $sample | ConvertFrom-Json -Depth 200
      Check (Test-PageSizeRow $state $sizes[$i]) "$($sizes[$i]) has centered text and a matching highlight"
    }
  }

  if ($ws.Key -eq 'ws-layout') {
    $gallery,$letter,$reopened,$photos,$all,$dismissed = 7..12 | ForEach-Object {
      Get-Content -Raw -LiteralPath (Join-Path $tmp "$($ws.File).tree.$_.json") | ConvertFrom-Json -Depth 200
    }
    $cards = @($gallery.elements | Where-Object { $_.key -like 'sheet-*' -and $_.role -eq 'button' })
    Check ($cards.Count -eq 26) 'all 26 formats have cards'
    Check (Test-PageSizeRow $letter 'Letter') 'An extra preset is visible as the active choice'
    Check (@($cards | Where-Object label -like 'No frame*').Count -eq 0) 'No frame has no fixed paper dimensions'
    Check ($letter.elements.text -like 'Letter *' -and !($letter.elements.key -contains 'sheet-2')) 'choosing Letter closes the gallery and updates the page'
    Check (@($reopened.elements | Where-Object { $_.key -eq 'sheet-2' -and $_.label -like '*current size' }).Count -eq 1) 'the gallery marks the current sheet on reopen'
    Check (@($photos.elements | Where-Object { $_.key -like 'sheet-*' -and $_.role -eq 'button' }).Count -eq 6) 'Photos filters to the six print sizes'
    Check (@($all.elements | Where-Object { $_.key -like 'sheet-*' -and $_.role -eq 'button' }).Count -eq 26) 'All restores every size'
    Check ($dismissed.elements.text -like 'Letter *' -and !($dismissed.elements.key -contains 'sheet-2')) 'Escape preserves the current sheet'
  }
  if ($ws.Key -eq 'ws-clean') {
    foreach ($key in 'tool-heal','tool-erase','tool-box','tool-corners') {
      Check ($tree.elements.key -contains $key) "$key is in Manual cleanup"
    }
  }

  # Header D sizes.
  $ctl = @($tabs) + @($exports | Select-Object -First 1)
  $hs = @($ctl | ForEach-Object { [math]::Round($_.bounds[3], 1) })
  Check (($hs | Sort-Object -Unique).Count -eq 1 -and [math]::Abs($hs[0] - $ControlHeight) -le 0.6) "Scan, tabs and Export are $ControlHeight px tall (got $($hs -join ', '))"
  if ($null -ne $list) {
    $group = $tree.elements | Where-Object key -eq 'workspace-controls'
    $mid = $group.rect[0] + $group.rect[2] / 2
    Check ($list.bounds[0] + $list.bounds[2] -lt $exports[0].bounds[0]) 'Export sits outside the workspace track'
    Check ([math]::Abs($mid - $W / 2) -le 1) "workspace bar centred (middle at $([math]::Round($mid, 1)) of $W)"
  }

  # One control only this workspace has.
  $o = $ws.Only
  $hit = @(Get-Nodes $panel | Where-Object {
      (-not $o.Role -or $_.role -eq $o.Role) -and (-not $o.Name -or $_.name -eq $o.Name) -and
      (-not $o.Key -or $_.key -eq $o.Key) -and (-not $o.NameLike -or $_.name -like $o.NameLike) })
  Check ($hit.Count -ge 1) "workspace shows its own control ($(($o.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ' '))"
}

# A fast reversal while the shared highlight is still travelling must not leave
# a second highlight. The same input under reduced motion must land immediately.
$rapid = @(
  @{ t = 0.2; type = 'click'; key = 'ws-light' }
  @{ t = 0.38; type = 'click'; key = 'ws-crop' }
  @{ t = 0.56; type = 'click'; key = 'ws-clean' }
)
$rapidFile = Join-Path $tmp 'rapid.json'
ConvertTo-Json -InputObject $rapid | Set-Content -Encoding utf8 $rapidFile
# Samples before, during and after each interaction use the same input in both modes.
$controlScript = Join-Path $PSScriptRoot 'controls.json'
$controlTimes = '0.2,0.43,0.9,2.17,2.33,2.8,3.43,3.61,4.08,4.25,4.68,5.31,5.53,6.03,7.9,8.08,8.55,8.73,9.2,9.38,9.85,10.55'
function Test-Travel($frames, $start, $path, $axis, $instant) {
  $coords = foreach ($i in $start..($start+2)) {
    $hit = @($frames[$i].elements | Where-Object path -like $path)
    if ($hit.Count -ne 1) { return $false }
    $hit[0].rect[$axis]
  }
  $a,$b,$c = $coords
  if ([math]::Abs($c-$a) -lt 2) { return $false }
  if ($instant) { return [math]::Abs($b-$c) -lt 0.05 }
  return ($b -gt [math]::Min($a,$c) -and $b -lt [math]::Max($a,$c))
}
function Test-FixedLabels($frames, $start, $path) {
  $bounds = foreach ($i in $start..($start+2)) {
    $labels = @($frames[$i].elements | Where-Object { $_.path -like $path -and $_.role -eq 'text' })
    if (!$labels.Count) { return $false }
    ($labels | ForEach-Object { "$($_.text) $($_.rect -join ',')" }) -join '|'
  }
  return ($bounds | Sort-Object -Unique).Count -eq 1
}
foreach ($reduced in '0','1') {
  $env:SHINSCAN_DEMO = 'glass'
  $env:SHINSCAN_TEXT_SIZE = $TextSize.ToString([Globalization.CultureInfo]::InvariantCulture)
  $env:SHINSCAN_FOLDER = Join-Path $tmp 'folder'
  $env:RUNE_PREFS_DIR = Join-Path $tmp 'prefs'
  $env:SHINSCAN_REDUCED_MOTION = $reduced
  $dest = Join-Path $tmp "motion-$reduced.json"
  $log = & $Exe --script $rapidFile --tree $dest --tree-at 0.33,0.51,0.69,1.3 --at 1.3 --fps 60 --size $Size --scale $Scale --theme $Theme --text-scale 1 2>&1 | ForEach-Object { $_ }
  $code = $LASTEXITCODE
  $controls = Join-Path $tmp "controls-$reduced.json"
  $controlLog = & $Exe --script $controlScript --tree $controls --tree-at $controlTimes --at 10.6 --fps 60 --size $Size --scale $Scale --theme $Theme --text-scale 1 2>&1 | ForEach-Object { $_ }
  $controlCode = $LASTEXITCODE
  Remove-Item Env:SHINSCAN_DEMO, Env:SHINSCAN_FOLDER, Env:RUNE_PREFS_DIR, Env:SHINSCAN_REDUCED_MOTION, Env:SHINSCAN_TEXT_SIZE
  Check ($controlCode -eq 0) "control replay ran (reduced motion $reduced)"
  if ($controlCode -eq 0) {
    $frames = 0..21 | ForEach-Object {
      Get-Content -Raw (Join-Path $tmp "controls-$reduced.$_.json") | ConvertFrom-Json -Depth 200
    }
    $instant = $reduced -eq '1'
    foreach ($case in @(
      @(0, '*/input.source/indicator', 0), @(3, '*/size-shortcuts/*/indicator', 0),
      @(6, '*/page.crop/*/control/thumb', 0), @(8, '*/page.crop/*/control/thumb', 0),
      @(11, '*/filter-indicator', 0), @(14, '*/tool-indicator', 1),
      @(16, '*/brush-indicator', 0), @(18, '*/brush-indicator', 1)
    )) {
      Check (Test-Travel $frames $case[0] $case[1] $case[2] $instant) "single indicator travels at $($case[1]) sample $($case[0]) (reduced motion $reduced)"
    }
    Check (Test-FixedLabels $frames 0 '*/input.source/*/label') 'source labels stay still'
    Check (Test-FixedLabels $frames 3 '*/size-shortcuts/*/label') 'paper size labels stay still'
    Check (Test-FixedLabels $frames 6 '*/page.crop/*') 'switch label stays still'
    $ghosts = @(15,17,19 | ForEach-Object { $frames[$_].elements } | Where-Object {
      $_.path -like '*/clean-scroll/*' -and $_.exiting -and $_.text -and $_.opacity -gt 0
    })
    Check ($ghosts.Count -eq 0) 'no old brush instructions or duplicate action labels during tool changes'
    $surface = $frames[21].elements | Where-Object key -eq 'brush-indicator'
    $rect = $frames[21].elements | Where-Object key -eq 'tool-box'
    Check ($surface -and $rect -and ($surface.rect -join ',') -eq ($rect.rect -join ',')) 'cleanup highlight lands on Rectangle'
  } else { $controlLog | Select-Object -Last 8 | ForEach-Object { Write-Host $_ } }
  Check ($code -eq 0) "rapid workspace changes ran (reduced motion $reduced)"
  if ($code -ne 0) { continue }
  $targets = 'ws-light','ws-crop','ws-clean','ws-clean'
  foreach ($index in 0..3) {
    $frame = Get-Content -Raw (Join-Path $tmp "motion-$reduced.$index.json") | ConvertFrom-Json -Depth 200
    $bubble = @($frame.elements | Where-Object key -eq 'workspace-indicator')
    $tab = $frame.elements | Where-Object key -eq $targets[$index]
    $landed = ($bubble[0].rect -join ',') -eq ($tab.rect -join ',')
    $instant = $reduced -eq '1' -or $index -eq 3
    Check ($bubble.Count -eq 1 -and $instant -eq $landed -and (Get-HeaderBounds $frame) -eq $headerBounds) "one bubble, fixed labels, correct landing at sample $index (reduced motion $reduced)"
  }
}

Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
Write-Host ''
if ($failures.Count -gt 0) {
  Write-Host "$($failures.Count) check(s) failed; screenshots and trees in $Out" -ForegroundColor Red
  exit 1
}
Write-Host "All checks passed; screenshots and trees in $Out" -ForegroundColor Green
exit 0
