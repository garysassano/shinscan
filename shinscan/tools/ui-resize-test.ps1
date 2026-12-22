<#
.SYNOPSIS
  Resizes a running ShinScan again and again, down to its smallest window, in each panel style.

.DESCRIPTION
  Every tenth of a second it checks that no area leaves the window or covers another, that the
  page keeps room, and that all widths are back once the window has its first size again.
  Build first: cargo build --release -j 6 (in shinscan/). Exit code 0 when everything holds.

.EXAMPLE
  pwsh -File shinscan/tools/ui-resize-test.ps1
#>
param(
  [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\shinscan.exe'),
  [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) 'ShinScan-resize')
)
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

$cases = @(
  @{ Name = 'rail'; Style = 'rail'; Text = '1' },
  @{ Name = 'tabs'; Style = 'tabs'; Text = '1' },
  @{ Name = 'accordion'; Style = 'accordion'; Text = '1' },
  @{ Name = 'rail-large-text'; Style = 'rail'; Text = '1.3' }
)
$results = $cases | ForEach-Object -ThrottleLimit 2 -Parallel {
  $case, $Exe, $Out = $_, $using:Exe, $using:Out
  # To 720 x 500 and back to 1600 x 940, pressing sections on the way.
  $events = @(
    @{ t = 0.4; type = 'resize'; dw = -880; dh = -440; dur = 1.0 },
    @{ t = 1.45; type = 'click'; key = 'ws-clean' },
    @{ t = 2.1; type = 'click'; key = 'ws-light' },
    @{ t = 2.3; type = 'resize'; dw = 600; dh = 0; dur = 0.7 },
    @{ t = 3.15; type = 'click'; key = 'ws-layout' },
    @{ t = 3.5; type = 'resize'; dw = -550; dh = 450; dur = 0.8 },
    @{ t = 4.5; type = 'resize'; dw = 830; dh = -10; dur = 0.8 }
  )
  # An open section of the list pushes the next ones out of a small window, so each is closed first.
  if ($case.Style -eq 'accordion') {
    $events += @{ t = 0.2; type = 'click'; key = 'ws-identify' }, @{ t = 1.65; type = 'click'; key = 'ws-clean' }, @{ t = 2.25; type = 'click'; key = 'ws-light' }
    $events = @($events | Sort-Object { $_.t })
  }
  $dir = Join-Path $Out $case.Name
  if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
  New-Item -ItemType Directory -Force "$dir/prefs", "$dir/folder" | Out-Null
  ConvertTo-Json -InputObject $events -Depth 4 | Set-Content -Encoding utf8 "$dir/events.json"
  $times = (0..55 | ForEach-Object { ($_ / 10).ToString([Globalization.CultureInfo]::InvariantCulture) }) -join ','
  $start = [Diagnostics.ProcessStartInfo]::new($Exe)
  foreach ($a in '--size', '1600x940', '--text-scale', '1', '--theme', 'dark', '--scale', '1', '--script', "$dir/events.json", '--tree', "$dir/run.json", '--tree-at', $times, '--fps', '20', '--at', '5.5') { $start.ArgumentList.Add($a) }
  $start.Environment['SHINSCAN_DEMO'] = 'glass'
  $start.Environment['SHINSCAN_FOLDER'] = "$dir/folder"
  $start.Environment['RUNE_PREFS_DIR'] = "$dir/prefs"
  $start.Environment['SHINSCAN_INSPECTOR'] = $case.Style
  $start.Environment['SHINSCAN_TEXT_SIZE'] = $case.Text
  $start.RedirectStandardOutput = $start.RedirectStandardError = $true
  $run = [Diagnostics.Process]::Start($start)
  $err = $run.StandardError.ReadToEndAsync()
  $log = $run.StandardOutput.ReadToEnd() + $err.Result
  $run.WaitForExit()
  $problems = [Collections.Generic.List[string]]::new()
  if ($run.ExitCode) { $problems.Add("the app ended with $($run.ExitCode): $log") }

  function Inside($a, $b) {
    $a[0] -ge $b[0] - 1 -and $a[1] -ge $b[1] - 1 -and $a[0] + $a[2] -le $b[0] + $b[2] + 1 -and $a[1] + $a[3] -le $b[1] + $b[3] + 1
  }
  $smallest = $false
  $first = $null
  for ($i = 0; $i -le 55 -and !$run.ExitCode; $i++) {
    $box = @{}
    foreach ($e in (Get-Content -Raw "$dir/run.$i.json" | ConvertFrom-Json -Depth 200).elements) {
      if ($e.key -and !$box.ContainsKey($e.key)) { $box[$e.key] = $e.rect }
    }
    $areas = 'top-header', 'pages-panel', 'canvas-stage', 'recipe-panel', 'status-bar'
    $missing = @('kit-root', 'canvas-tools', 'canvas-slot', 'scan-menu-trigger', 'export', 'settings-trigger', 'image') + $areas | Where-Object { !$box[$_] -or $box[$_][2] -le 0 -or $box[$_][3] -le 0 }
    if ($missing) { $problems.Add("frame ${i}: no $($missing -join ', ')"); continue }
    $w, $h = $box['kit-root'][2..3]
    $at = "frame $i ($([math]::Round($w)) x $([math]::Round($h)))"
    foreach ($a in $areas) { if (!(Inside $box[$a] $box['kit-root'])) { $problems.Add("${at}: $a leaves the window") } }
    # Left to right between the two bars.
    $p, $c, $r = $box['pages-panel'], $box['canvas-stage'], $box['recipe-panel']
    if ($p[0] + $p[2] -gt $c[0] + 1 -or $c[0] + $c[2] -gt $r[0] + 1) { $problems.Add("${at}: pages, canvas and panel overlap") }
    foreach ($a in $p, $c, $r) {
      if ($a[1] -lt $box['top-header'][1] + $box['top-header'][3] - 1 -or $a[1] + $a[3] -gt $box['status-bar'][1] + 1) { $problems.Add("${at}: an area covers a bar") }
    }
    foreach ($pair in @('scan-menu-trigger', 'top-header'), @('export', 'top-header'), @('settings-trigger', 'status-bar'), @('canvas-tools', 'canvas-stage'), @('canvas-slot', 'canvas-stage')) {
      if (!(Inside $box[$pair[0]] $box[$pair[1]])) { $problems.Add("${at}: $($pair[0]) leaves $($pair[1])") }
    }
    if ($box['scan-menu-trigger'][0] + $box['scan-menu-trigger'][2] -gt $box['export'][0]) { $problems.Add("${at}: the scanner button reaches Export") }
    if ($box['canvas-slot'][2] -lt 230 -or $box['canvas-slot'][3] -lt 190) { $problems.Add("${at}: the page has only $($box['canvas-slot'][2]) x $($box['canvas-slot'][3])") }
    if ($w -eq 720 -and $h -eq 500) { $smallest = $true }
    if ($i -in 0, 55) {
      $all = ($areas | ForEach-Object { ($box[$_] | ForEach-Object { [math]::Round($_, 1) }) -join ',' }) -join ' / '
      if (!$i) { $first = $all } elseif ($all -ne $first -or $w -ne 1600 -or $h -ne 940) { $problems.Add("${at}: not back to the first layout: $first, now $all") }
    }
  }
  if (!$run.ExitCode -and !$smallest) { $problems.Add('the window never reached 720 x 500') }
  [pscustomobject]@{ Name = $case.Name; Problems = $problems }
}

$bad = @($results | Where-Object { $_.Problems.Count })
foreach ($r in $results) {
  if ($r.Problems.Count) {
    Write-Host "  FAIL $($r.Name): $($r.Problems.Count) problems" -ForegroundColor Red
    $r.Problems | Select-Object -First 8 | ForEach-Object { Write-Host "       $_" }
  } else { Write-Host "  ok   $($r.Name): 56 frames, down to 720 x 500 and back" }
}
if ($bad.Count) { exit 1 }
