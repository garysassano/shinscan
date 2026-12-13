# Replay the built-in page or a saved 300 dpi receipt. Save a trace of committed state and compare it
# with the radio selection and switch check states that a screen reader receives.
param(
  [string]$Receipt,
  [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) ("shinscan-state-" + [guid]::NewGuid().ToString('N'))),
  [string]$Exe = (Join-Path $PSScriptRoot '../target/release/shinscan.exe')
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force "$Out/prefs","$Out/folder" | Out-Null
$Out = (Resolve-Path $Out).Path
$steps = @(
  'ws-identify','all-types','type-receipt','ws-crop','segment0','page.straighten',
  'ws-clean','ws-light','ws-scan','ws-identify','ws-crop',
  'duplicate-page','segment1','page.straighten','ws-clean','ws-crop',
  'page-1','page-2','page-1','custom-size','Escape'
)
$events = for ($i = 0; $i -lt $steps.Count; $i++) {
  $t = 0.3 + 0.55 * $i
  if ($steps[$i] -eq 'Escape') { @{type='key'; name='Escape'; t=$t} }
  else { @{type='click'; key=$steps[$i]; t=$t} }
}
$events | ConvertTo-Json | Set-Content "$Out/steps.json" -Encoding utf8
$times = '3.5,6.2,8.95,9.5,10.05,10.6,11.15,11.7'
$trace = "$Out/pages.jsonl"
if (Test-Path -LiteralPath $trace) { throw 'Choose a new output directory to keep the previous state log.' }
$inputPage = if ($Receipt) { (Resolve-Path -LiteralPath $Receipt).Path } else { 'glass' }
if ($Receipt -and !(Test-Path -LiteralPath $inputPage -PathType Leaf)) { throw 'Expected a receipt image file.' }
$vars = @{SHINSCAN_DEMO=$inputPage; SHINSCAN_DPI='300'; SHINSCAN_FOLDER="$Out/folder"; RUNE_PREFS_DIR="$Out/prefs"; SHINSCAN_STATE_LOG=$trace; SHINSCAN_TEXT_SIZE='1'}
$old = @{}
try {
  foreach ($k in $vars.Keys) {
    $old[$k] = [Environment]::GetEnvironmentVariable($k)
    [Environment]::SetEnvironmentVariable($k, $vars[$k])
  }
  & $Exe --script "$Out/steps.json" --realtime --tree "$Out/page.json" --tree-at $times --size 1100x720 --theme dark --scale 1 --text-scale 1 --at 11.8 --fps 60
  if ($LASTEXITCODE -ne 0) { throw 'Replay failed' }
} finally {
  foreach ($k in $old.Keys) { [Environment]::SetEnvironmentVariable($k, $old[$k]) }
}
$states = @(Get-Content $trace | ForEach-Object { ConvertFrom-Json $_ -Depth 100 })
if (@($states | Where-Object { $_.selected -ne $_.owner }).Count) { throw 'Wrong control owner' }
$round = @($states | Where-Object {
  $_.pages.Count -eq 1 -and $_.pages[0].edits.manual -contains 'page.straighten'
})
if (($round.tab | Select-Object -Unique).Count -ne 5) { throw 'Did not visit all five workspaces' }
function Read-Edits($page) { $page.edits | ConvertTo-Json -Compress -Depth 100 }
$first = Read-Edits $round[0].pages[0]
foreach ($row in $round) {
  if ((Read-Edits $row.pages[0]) -ne $first) { throw "Tab changed the recipe in $($row.tab)" }
}
$last = $states[-1]
$a,$b = $last.pages
if ($last.pages.Count -ne 2 -or $a.capture -ne $b.capture -or $a.id -eq $b.id -or $last.selected -ne $a.id) { throw 'Copy or selection mismatch' }
if ($a.pending -or $b.pending -or (Read-Edits $a) -ne $first) { throw 'Copy changed its source or did not finish' }
if ($a.edits.type -ne 'Receipt' -or $b.edits.type -ne 'Receipt' -or
    $a.edits.settings.straighten -or !$b.edits.settings.straighten -or
    ($a.edits.settings.paper -join ',') -ne '210,297' -or ($b.edits.settings.paper -join ',') -ne '148,210') {
  throw 'Incorrect final page settings'
}
if ($Receipt -and (($a.output_px -join ',') -ne '2480,3508' -or ($b.output_px -join ',') -ne '1748,2480')) {
  throw 'Rendered receipt does not match the two output sheets'
}
function Get-Controls($node) {
  if (!$node) { return }
  if ($node.key -eq 'page.straighten') { $node }
  foreach ($child in $node.children) { Get-Controls $child }
}
foreach ($i in 0..7) {
  $tree = Get-Content -Raw "$Out/page.$i.json" | ConvertFrom-Json -Depth 200
  if ($i -eq 6) {
    if ($tree.elements.key -notcontains 'output-field-1') { throw 'Custom dimensions inaccessible' }
    continue
  }
  $copy = $i -in 2,4
  $expected = if ($copy) { 'A5' } else { 'A4' }
  $switch = @(Get-Controls $tree.accessibility)
  $radio = @($tree.elements | Where-Object { $_.path -like '*/size-shortcuts/*' -and $_.itemSelected })
  if ($switch.Count -ne 1 -or ($switch[0].states -contains 'checked') -ne $copy -or
      $radio.Count -ne 1 -or $radio[0].label -ne $expected) { throw "Visible settings mismatch at sample $i" }
}
Write-Host "Five workspaces, two pages, one capture. All checks passed. State log at $trace"
