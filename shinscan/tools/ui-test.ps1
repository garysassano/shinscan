<#
.SYNOPSIS
  Clicks through the window in each of the three panel styles and checks what is where.

.DESCRIPTION
  Runs the release build headless on the built-in test page (SHINSCAN_DEMO=glass), with settings
  and folders of its own, and checks:
    - the five sections open with their own controls, and only their own;
    - nothing above, beside or below the panel moves when a section opens;
    - the scanner's controls are under the scanner button and nowhere in the panel;
    - the rows in the scan settings are alike, and with an empty canvas their list opens where it
      was asked for, not at the copy in the middle;
    - A4, A5 and Item size are highlighted exactly where their words are;
    - the type and size galleries, and every page of Settings, open and close;
    - Earlier scans lists a kept original, lets it be picked, and closes.
  Build first: cargo build --release -j 6 (in shinscan/; dxcompiler.dll beside the exe).
  Exit code 0 when every check passes, 1 otherwise.

.EXAMPLE
  pwsh -File shinscan/tools/ui-test.ps1
  pwsh -File shinscan/tools/ui-test.ps1 -Size 1100x720 -TextSize 1.3 -Theme light
#>
param(
  [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) 'ShinScan-ui-test'),
  [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\shinscan.exe'),
  [string]$Size = '1440x900',
  [ValidateSet('dark', 'light')][string]$Theme = 'dark',
  [double]$TextSize = 1
)
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$Picture = (Get-ChildItem (Join-Path $PSScriptRoot '..\..\docs\images') -Filter *.png | Select-Object -First 1).FullName

$results = 'rail', 'tabs', 'accordion' | ForEach-Object -ThrottleLimit 3 -Parallel {
  $style = $_
  $Exe, $Out, $Size, $Theme, $TextSize = $using:Exe, $using:Out, $using:Size, $using:Theme, $using:TextSize
  $lines = [Collections.Generic.List[object]]::new()
  function Check([bool]$ok, [string]$what) { $lines.Add([pscustomobject]@{ Ok = $ok; What = "[$style] $what" }) }

  $sections = @(
    @{ Key = 'ws-identify'; Name = 'Document type'; Own = 'all-types' },
    @{ Key = 'ws-crop'; Name = 'Crop and straighten'; Own = 'page.straighten' },
    @{ Key = 'ws-clean'; Name = 'Clean up'; Own = 'clean-advanced-toggle' },
    @{ Key = 'ws-light'; Name = 'Light and color'; Own = 'light-advanced-toggle' },
    @{ Key = 'ws-layout'; Name = 'Page layout'; Own = 'size-shortcuts' }
  )
  $sizes = 'A4', 'A5', 'Item size'
  $settings = 'saving', 'originals', 'new-pages', 'shortcuts', 'about', 'appearance'

  # Every step presses something; most take a picture of the elements afterwards.
  $events = [Collections.Generic.List[object]]::new()
  $shots = [ordered]@{}
  $script:t = 0.4
  function Press([string]$key, [string]$shot) {
    $events.Add(@{ t = [math]::Round($script:t, 2); type = 'click'; key = $key; wait_s = 3 })
    if ($shot) { $shots[$shot] = [math]::Round($script:t + 0.4, 2) }
    $script:t += 0.5
  }
  function Escape([string]$shot) {
    $events.Add(@{ t = [math]::Round($script:t, 2); type = 'key'; name = 'Escape' })
    if ($shot) { $shots[$shot] = [math]::Round($script:t + 0.4, 2) }
    $script:t += 0.5
  }
  # The list can have several sections open: each is closed again. It starts with the first open.
  $list = $style -eq 'accordion'
  if ($list) { Press 'ws-identify' }
  foreach ($s in $sections) {
    Press $s.Key $s.Key
    if ($s.Key -eq 'ws-layout') {
      0..2 | ForEach-Object { Press "segment$_" "size$_" }
      Press 'all-sizes' 'sizes'
      Escape
    }
    if ($s.Key -eq 'ws-identify') {
      Press 'all-types' 'types'
      Press 'type-group-1' 'paper'
      Escape 'closed'
    }
    if ($s.Key -eq 'ws-light') {
      Press 'segment1' 'gray'
      Press 'look-split'
      # The divider comes with the picture of the page before its changes, so this waits for it.
      Press 'look-divider' 'split'
      Press 'look-before' 'before'
      Press 'look-after' 'after'
      # In a small window it is below the fold.
      $scroll = if ($list) { 'adjustments-scroll' } else { 'recipe-scroll' }
      $events.Add(@{ t = [math]::Round($script:t, 2); type = 'wheel'; key = $scroll; dy = -400 }); $script:t += 0.3
      Press 'light-advanced-toggle' 'light-more'
      Press 'light-advanced-toggle'
    }
    if ($list) {
      if ($s.Key -eq 'ws-light') { $events.Add(@{ t = [math]::Round($script:t, 2); type = 'wheel'; key = 'adjustments-scroll'; dy = 2000 }); $script:t += 0.3 }
      Press $s.Key
    }
  }
  Press 'scan-menu-trigger' 'scan'
  Escape
  Press 'pages-open'
  Press 'earlier-page-0' 'earlier'
  Escape 'earlier-closed'
  Press 'settings-trigger' 'settings'
  foreach ($p in $settings) { Press "settings-$p" "settings-$p" }
  Press 'settings-done' 'end'
  # The empty canvas has the same choices as the menu: each list opens where it was asked for.
  Press 'remove-page'
  Press 'scan-menu-trigger'
  Press 'input.resolution-trigger' 'list-menu'
  Press 'option2' 'list-picked'
  Escape
  # In a small window the canvas has it below the fold.
  $events.Add(@{ t = [math]::Round($script:t, 2); type = 'wheel'; key = 'detail-300'; dy = -400 }); $script:t += 0.3
  Press 'first.input.resolution-trigger' 'list-canvas'

  $dir = Join-Path $Out $style
  if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
  $kept = "$dir/folder/Originals/2026-01-02 03.04.05"
  New-Item -ItemType Directory -Force "$dir/prefs", $kept | Out-Null
  Copy-Item $using:Picture "$kept/scan0001-original.png"
  ConvertTo-Json -InputObject $events -Depth 4 | Set-Content -Encoding utf8 "$dir/script.json"
  $inv = [Globalization.CultureInfo]::InvariantCulture
  $start = [Diagnostics.ProcessStartInfo]::new($Exe)
  foreach ($a in '--script', "$dir/script.json", '--at', $script:t.ToString($inv), '--snap', "$dir/end.png", '--tree', "$dir/run.json",
    '--tree-at', (($shots.Values | ForEach-Object { $_.ToString($inv) }) -join ','), '--size', $Size, '--scale', '1', '--theme', $Theme, '--text-scale', '1') { $start.ArgumentList.Add($a) }
  # The styles run side by side, so each process gets its own surroundings.
  $start.Environment['SHINSCAN_DEMO'] = 'glass'
  $start.Environment['SHINSCAN_FOLDER'] = "$dir/folder"
  $start.Environment['RUNE_PREFS_DIR'] = "$dir/prefs"
  $start.Environment['SHINSCAN_INSPECTOR'] = $style
  $start.Environment['SHINSCAN_TEXT_SIZE'] = $TextSize.ToString($inv)
  $start.Environment['SHINSCAN_REDUCED_MOTION'] = '1'
  $start.RedirectStandardOutput = $start.RedirectStandardError = $true
  $run = [Diagnostics.Process]::Start($start)
  $err = $run.StandardError.ReadToEndAsync()
  $log = $run.StandardOutput.ReadToEnd() + $err.Result
  $run.WaitForExit()
  Check ($run.ExitCode -eq 0) "the app ran (exit $($run.ExitCode))"
  if ($run.ExitCode) { $lines.Add([pscustomobject]@{ Ok = $false; What = $log }); return $lines }

  $trees = @{}
  $i = 0
  foreach ($name in $shots.Keys) {
    $trees[$name] = @((Get-Content -Raw "$dir/run.$i.json" | ConvertFrom-Json -Depth 200).elements)
    $i++
  }
  function Has($shot, [string]$key) { @($trees[$shot] | Where-Object { $_.key -eq $key }).Count -gt 0 }
  function Frame($shot) {
    # The canvas follows the page's size, so it is the areas around it that must not move.
    ($trees[$shot] | Where-Object { $_.key -in 'top-header', 'scan-menu-trigger', 'export', 'pages-panel', 'canvas-stage', 'canvas-tools', 'recipe-panel', 'status-bar' } |
      ForEach-Object { "$($_.key) $(($_.rect | ForEach-Object { [math]::Round($_, 1) }) -join ',')" }) -join '; '
  }

  $still = Frame 'ws-identify'
  foreach ($s in $sections) {
    $e = $trees[$s.Key]
    Check (Has $s.Key $s.Own) "$($s.Name) shows its own controls"
    $foreign = @($sections | Where-Object { $_.Key -ne $s.Key -and (Has $s.Key $_.Own) } | ForEach-Object Name)
    Check ($foreign.Count -eq 0) "$($s.Name) shows no other section's controls ($($foreign -join ', '))"
    if (!$list) {
      $panel = $e | Where-Object { $_.key -eq 'recipe-panel' } | Select-Object -First 1
      Check ($panel.label -eq $s.Name) "the panel is named $($s.Name) (got $($panel.label))"
    }
    Check ((Frame $s.Key) -eq $still) "nothing around the panel moves for $($s.Name)"
    $scanner = @($e | Where-Object { $_.path -like '*/recipe-panel/*' -and $_.key -in 'device-trigger', 'refresh-scanners', 'scan-menu-done' })
    Check ($scanner.Count -eq 0) "$($s.Name) has no scanner controls"
  }
  Check ((Has 'scan' 'device-trigger') -and (Has 'scan' 'refresh-scanners') -and (Has 'scan' 'scan-menu-done')) 'the scanner button opens the scan settings'
  $rows = @($trees['scan'] | Where-Object { $_.path -like '*scan-menu*' -and ($_.key -match '^detail-\d+$' -or $_.key -eq 'input.resolution-trigger') -and $_.rect } | ForEach-Object { ($_.rect[0, 2, 3] | ForEach-Object { [math]::Round($_, 1) }) -join ' ' } | Sort-Object -Unique)
  Check ($rows.Count -eq 1) "Other resolutions is a row like the ones above it ($($rows -join ' | '))"

  Check ((Has 'split' 'before-badge') -and (Has 'split' 'after-badge') -and !(@('before', 'after') | Where-Object { (Has $_ 'before-badge') -or (Has $_ 'after-badge') })) 'the two sides of Split have their names, and Before and After alone have none'
  $said = @('before', 'after' | ForEach-Object { $shot = $_; ($trees[$shot] | Where-Object { $_.path -like '*status-bar*' -and $_.text -like 'Page *' } | Select-Object -First 1).text })
  Check ($said[0] -and $said[0] -eq $said[1]) "the status line is the same in Before and After ($($said -join ' | '))"
  Check (!(Has 'ws-light' 'hist') -and (Has 'light-more' 'hist') -and (Has 'light-more' 'curve-plot')) 'the histogram and curve are under Advanced in Light and color'

  for ($n = 0; $n -lt 3; $n++) {
    $row = @($trees["size$n"] | Where-Object { $_.path -like '*/size-shortcuts/*' })
    $cells = @($row | Where-Object role -eq 'radio' | Sort-Object { $_.rect[0] })
    $chosen = @($cells | Where-Object itemSelected)
    $mark = @($row | Where-Object key -eq 'indicator')
    Check ($cells.Count -eq 3 -and $chosen.Count -eq 1 -and $chosen[0].label -eq $sizes[$n]) "$($sizes[$n]) is chosen"
    Check ($chosen.Count -eq 1 -and $mark.Count -eq 1 -and ($mark[0].rect -join ',') -eq ($chosen[0].rect -join ',')) "$($sizes[$n]) is highlighted where it stands"
  }
  $cards = @($trees['sizes'] | Where-Object { $_.key -match '^sheet-\d+$' -and $_.role -eq 'button' }).Count
  Check ($cards -eq 26) "the size gallery has all 26 sizes ($cards)"
  $types = @($trees['types'] | Where-Object { $_.key -like 'type-*' -and $_.key -notlike 'type-group-*' }).Count
  Check ($types -eq 12) "the type gallery has all 12 types ($types)"
  Check ((Has 'paper' 'type-receipt') -and (Has 'paper' 'type-invoice') -and !(Has 'paper' 'type-id')) 'its Paper filter shows paper'
  Check (!(Has 'closed' 'type-receipt')) 'Escape closes the gallery'
  $page = @($trees['earlier'] | Where-Object key -eq 'earlier-page-0')
  Check ((Has 'earlier' 'earlier-folder-0') -and !(Has 'earlier' 'earlier-folder-1') -and $page.Count -eq 1) 'Open lists the kept original'
  Check (!(Has 'earlier-closed' 'earlier-page-0')) 'Escape closes Open'
  foreach ($p in $settings) { Check (Has "settings-$p" "settings-$p-body") "Settings has $p" }
  function Rows($shot) { ($trees[$shot] | Where-Object { $_.path -like '*scan-menu*' -and ($_.key -match '^detail-\d+$' -or $_.key -eq 'input.resolution-trigger') } | ForEach-Object { "$($_.key) $($_.rect -join ',')" }) -join '; ' }
  Check ((Rows 'list-picked') -and (Rows 'list-picked') -eq (Rows 'list-menu')) 'choosing another resolution moves no row'
  foreach ($at in @{ Shot = 'list-menu'; Key = '' }, @{ Shot = 'list-canvas'; Key = 'first.' }) {
    $e = $trees[$at.Shot]
    $lists = @($e | Where-Object role -eq 'listbox')
    $from = @($e | Where-Object key -eq "$($at.Key)input.resolution-trigger")
    Check ($lists.Count -eq 1 -and $from.Count -eq 1 -and [math]::Abs($lists[0].rect[0] - $from[0].rect[0]) -lt 1 -and [math]::Abs($lists[0].rect[2] - $from[0].rect[2]) -lt 1) "$($at.Shot): Other resolutions opens at the one that was pressed"
    $shown = @($e | Where-Object key -match '^detail-\d+$' | ForEach-Object { $_.key -replace '\D' } | Sort-Object -Unique)
    $offered = @($e | Where-Object role -eq 'option' | ForEach-Object { $_.label -replace '\D' })
    Check ($offered.Count -gt 0 -and !($offered | Where-Object { $_ -in $shown })) "$($at.Shot): it lists only what the rows leave out ($($offered -join ', '))"
  }
  Check (!(Has 'end' 'settings-done') -and (Frame 'end') -eq $still) 'Done closes Settings and everything is where it was'
  $lines
}

$failed = 0
foreach ($r in $results) {
  if ($r.Ok) { Write-Host "  ok   $($r.What)" } else { Write-Host "  FAIL $($r.What)" -ForegroundColor Red; $failed++ }
}
if ($failed) {
  Write-Host "$failed of $($results.Count) checks failed. See $Out" -ForegroundColor Red
  exit 1
}
Write-Host "All $($results.Count) checks passed. Pictures in $Out"
