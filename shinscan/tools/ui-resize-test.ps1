<#
  Resize a running ShinScan repeatedly, including the native minimum and both
  orientations of the Pages strip. Each run uses its own synthetic scan and
  preference file. Run with pwsh -File shinscan/tools/ui-resize-test.ps1
#>
param(
  [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\shinscan.exe'),
  [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) "shinscan-resize-$([guid]::NewGuid())")
)
$ErrorActionPreference = 'Stop'
$events = @(
  @{t=0.15; type='click'; key='ws-identify'}
  @{t=0.75; type='click'; key='ws-crop'}
  @{t=0.4; type='resize'; dw=-880; dh=-440; dur=1.0}
  @{t=1.65; type='click'; key='ws-clean'}
  @{t=2.0; type='click'; key='ws-light'}
  @{t=2.25; type='click'; key='ws-layout'}
  @{t=2.3; type='resize'; dw=600; dh=0; dur=0.7}
  @{t=3.15; type='click'; key='ws-scan'}
  @{t=3.5; type='resize'; dw=-550; dh=450; dur=0.8}
  @{t=4.5; type='resize'; dw=830; dh=-10; dur=0.8}
)
function Assert-Layout($condition, $why) {
  if (!$condition) { throw "$case frame $i ($w x $h) $why. See $dir" }
}
function Get-Box($key) {
  $box = $boxes[$key]
  Assert-Layout ($box.Count -eq 4 -and $box[2] -gt 0 -and $box[3] -gt 0) "Missing $key"
  return $box
}
function Test-Inside($a,$b) {
  return ($a[0] -ge $b[0]-1 -and $a[1] -ge $b[1]-1 -and
          $a[0]+$a[2] -le $b[0]+$b[2]+1 -and $a[1]+$a[3] -le $b[1]+$b[3]+1)
}
$times = (0..55 | ForEach-Object { ($_/10).ToString([Globalization.CultureInfo]::InvariantCulture) }) -join ','
$save = @{}
foreach ($name in 'RUNE_PREFS_DIR','SHINSCAN_DEMO','SHINSCAN_TEXT_SIZE','SHINSCAN_FOLDER') {
  $save[$name] = [Environment]::GetEnvironmentVariable($name)
}
try {
  foreach ($case in 'bottom','wide-left') {
    $left = $case -eq 'wide-left'
    $dir = [IO.Path]::GetFullPath((Join-Path $Out $case))
    $env:RUNE_PREFS_DIR = "$dir/prefs"
    $env:SHINSCAN_FOLDER = "$dir/out"
    $env:SHINSCAN_DEMO = 'glass'
    $env:SHINSCAN_TEXT_SIZE = if ($left) { '1.3' } else { '1' }
    New-Item -ItemType Directory -Force "$dir/prefs/ShinScan","$dir/out" | Out-Null
    if ($left) {
      @{state=@{pages_left=$true;pages_w=460;recipe_w=560}} | ConvertTo-Json -Depth 4 |
        Set-Content "$dir/prefs/ShinScan/prefs.json" -Encoding utf8NoBOM
    }
    ConvertTo-Json -InputObject $events | Set-Content "$dir/events.json" -Encoding utf8NoBOM
    & $Exe --size 1600x940 --text-scale 1 --theme dark --scale 1 --script "$dir/events.json" --tree "$dir/run.json" --tree-at $times --fps 20 --at 5.5 2>&1 | Out-Host
    if ($LASTEXITCODE) { throw "Renderer failed in $dir" }
    $minimum = $false
    $seen = @{}
    for ($i=0; $i -le 55; $i++) {
      $tree = Get-Content -Raw "$dir/run.$i.json" | ConvertFrom-Json -Depth 200
      $boxes = @{}
      foreach ($e in $tree.elements) {
        if ($e.key) { $boxes[$e.key] = $e.rect }
        if ($e.label -eq 'Tools' -and $e.role -eq 'toolbar') { $boxes['rail'] = $e.rect }
        if ($e.key -eq 'recipe-panel') { $seen[$e.label] = $true }
      }
      $window = Get-Box 'kit-root'
      $w,$h = $window[2..3]
      $image = Get-Box 'image'
      $pages = Get-Box 'pages-panel'
      $panel = Get-Box 'recipe-panel'
      $status = Get-Box 'status-bar'
      if ($boxes.ContainsKey('scan-scroll')) {
        Assert-Layout (Test-Inside (Get-Box 'device-trigger') (Get-Box 'scan-scroll')) 'Scanner clipped'
      }
      if ($boxes.ContainsKey('identify-scroll')) {
        Assert-Layout (Test-Inside (Get-Box 'all-types') $panel) 'Document type clipped'
      }
      $tools = Get-Box 'tools-scroll'
      $edge = 0
      foreach ($key in 'ws-scan','ws-identify','ws-crop','ws-clean','ws-light','ws-layout','export','settings-trigger') {
        $tab = Get-Box $key
        Assert-Layout ((Test-Inside $tab $window) -and $tab[0] -ge $edge-1 -and $tab[1]+$tab[3] -le $panel[1]+1) "Header collision at $key"
        $edge = $tab[0]+$tab[2]
      }
      foreach ($key in 'recipe-panel','image','pages-panel','status-bar','tools-scroll') {
        $box = Get-Box $key
        Assert-Layout (Test-Inside $box $window) "$key outside window"
        if ($key -ne 'status-bar') { Assert-Layout ($box[1]+$box[3] -le $status[1]+1) "$key overlaps status" }
      }
      Assert-Layout (Test-Inside (Get-Box 'appearance-trigger') $status) 'Appearance clipped'
      $list = if ($boxes.ContainsKey('pages-scroll')) { Get-Box 'pages-scroll' } else { Get-Box 'pages-strip' }
      Assert-Layout (Test-Inside (Get-Box 'page-1') $list) 'Thumbnail clipped'
      Assert-Layout (Test-Inside (Get-Box 'rail') $tools) 'Tools clipped'
      Assert-Layout ($image[2] -ge 190 -and $image[3] -ge 190 -and $image[0]+$image[2] -le $panel[0] -and $tools[0]+$tools[2] -le $image[0]) 'Preview lost space'
      $vertical = $pages[0]+$pages[2] -le $tools[0]+1
      if (!$vertical) {
        Assert-Layout ($tools[1]+$tools[3] -le $pages[1]+1 -and $image[1]+$image[3] -le $pages[1]+1) 'Overlap with bottom strip'
      }
      if ($w -eq 720 -and $h -eq 500) {
        $minimum = $true
        Assert-Layout (!$vertical) 'Pages should be below preview at minimum size'
      }
      if (!$left) { Assert-Layout (!$vertical) 'Pages moved without a left preference' }
      if ($i -in 0,55) {
        Assert-Layout ($vertical -eq $left -and $w -eq 1600 -and $h -eq 940) 'Window or Pages placement changed'
        $bounds = ($panel + $pages + $image) -join ','
        if (!$i) { $initial = $bounds } else { Assert-Layout ($bounds -eq $initial) 'Panel widths failed to recover' }
      }
    }
    Assert-Layout ($minimum -and $seen.Count -eq 6) 'Missing minimum size or workspace'
    Write-Host "$case passed 56 frames across all six workspaces"
  }
} finally {
  foreach ($name in $save.Keys) { [Environment]::SetEnvironmentVariable($name,$save[$name]) }
}
