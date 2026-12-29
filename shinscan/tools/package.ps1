# Builds the ready-to-run Windows download: a zip with the app, its helpers and the licenses.
# Used by .github/workflows/build.yml, and works the same on any computer that can build ShinScan.
#   pwsh -File shinscan/tools/package.ps1            -> shinscan/target/package/ShinScan-v<version>-windows-x64.zip
param([int]$Jobs = 6, [string]$Version = '', [switch]$SkipBuild, [switch]$IncludeDxc)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = Split-Path $PSScriptRoot
$out = Join-Path $root 'target/package'
$x64 = 'x86_64-pc-windows-msvc'; $x86 = 'i686-pc-windows-msvc'
Push-Location $root
try {
  $meta = cargo metadata --format-version 1 --locked --filter-platform $x64 | ConvertFrom-Json -Depth 100
  $version = ($meta.packages | Where-Object name -eq 'shinscan').version
  $label = if ($Version) { $Version } else { "v$version" }

  # The C runtime goes into the programs: a fresh Windows does not have VCRUNTIME140.dll.
  if (!$SkipBuild) {
    $flags = $env:RUSTFLAGS
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try {
      cargo build --locked --profile dist -j $Jobs --target $x64 -p shinscan -p shinscan-twain
      cargo build --locked --profile dist -j $Jobs --target $x86 -p shinscan-twain
    } finally { $env:RUSTFLAGS = $flags }
  }

  $name = "ShinScan-$label-windows-x64"
  $dir = Join-Path $out $name
  if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
  New-Item -ItemType Directory -Force $dir | Out-Null
  Copy-Item "target/$x64/dist/shinscan.exe" "$dir/ShinScan.exe"
  # Scanner drivers come in 64 and 32 bits; each kind needs a helper of its own.
  Copy-Item "target/$x64/dist/shinscan-twain.exe" $dir
  Copy-Item "target/$x86/dist/shinscan-twain.exe" "$dir/shinscan-twain32.exe"
  # Upstream Rune ships precompiled .dxbc bytecode for built-in shaders; Windows' built-in
  # d3dcompiler_47.dll (FXC) compiles ShinScan's 3 small custom shaders in ~85 ms, saving
  # ~14.3 MB on every download. Pass -IncludeDxc only if an explicit DXC bundle is desired.
  if ($IncludeDxc) {
    $dxc = Get-ChildItem "${env:ProgramFiles(x86)}/Windows Kits/10/Redist" -Recurse -Filter dxcompiler.dll |
      Where-Object { $_.Directory.Name -eq 'x64' } | Sort-Object { [version]$_.VersionInfo.FileVersionRaw } | Select-Object -Last 1
    if (!$dxc) { throw 'dxcompiler.dll is missing. Install the Windows 11 SDK (10.0.26100 or newer).' }
    Copy-Item $dxc.FullName $dir
  }

  # Licenses of everything inside the programs, each text once.
  $rune = Join-Path (Split-Path $root) 'third_party/rune'
  $texts = [ordered]@{}
  $bare = [Collections.Generic.List[string]]::new()
  function Add-License([string]$file, [string]$who) {
    $text = ([IO.File]::ReadAllText($file) -replace "`r`n", "`n").Trim()
    if (!$texts.Contains($text)) { $texts[$text] = [Collections.Generic.List[string]]::new() }
    if (!$texts[$text].Contains($who)) { $texts[$text].Add($who) }
  }
  foreach ($p in $meta.packages | Where-Object { !$_.name.StartsWith('shinscan') } | Sort-Object name, version) {
    $who = "$($p.name) $($p.version) ($($p.license))"
    $folder = Split-Path $p.manifest_path
    $files = @(Get-ChildItem $folder -File | Where-Object Name -Match '^(LICEN[SC]E|COPYING|NOTICE|UNLICENSE|THIRD_PARTY)')
    if (!$files -and $p.manifest_path.StartsWith((Resolve-Path $rune).Path)) { $files = @(Get-Item "$rune/LICENSE") }
    if (!$files) { $bare.Add("$who  $($p.repository)") }
    foreach ($f in $files) { Add-License $f.FullName $who }
  }
  Add-License "$rune/THIRD_PARTY_NOTICES.md" 'Rune, parts by others'
  Add-License "$rune/crates/rune/assets/Inter-LICENSE.txt" 'Inter (font)'
  Add-License "$rune/crates/rune/assets/IBMPlexMono-LICENSE.txt" 'IBM Plex Mono (font)'
  $lines = [Collections.Generic.List[string]]::new()
  $lines.Add("ShinScan $version contains software by others, under the licenses below.")
  if ($IncludeDxc) {
    $lines.Add('dxcompiler.dll is the DirectX Shader Compiler, (c) Microsoft Corporation, shipped as the Windows SDK license allows.')
  }
  foreach ($t in $texts.Keys) { $lines.Add("`n$('=' * 78)`n$($texts[$t] -join "`n")`n$('-' * 78)`n$t") }
  if ($bare.Count) { $lines.Add("`n$('=' * 78)`nPublished without a license text of their own:`n$($bare -join "`n")") }
  [IO.File]::WriteAllText("$dir/Licenses.txt", (($lines -join "`n") -replace "`n", "`r`n"))

  # What must hold for a download: starts without extra installs, opens no console window, draws.
  foreach ($exe in Get-ChildItem $dir -Filter *.exe) {
    $bytes = [IO.File]::ReadAllBytes($exe.FullName)
    if ([Text.Encoding]::Latin1.GetString($bytes) -match 'VCRUNTIME140|MSVCP140') { throw "$($exe.Name) needs the Visual C++ runtime" }
    if ($exe.Name -eq 'ShinScan.exe') {
      $pe = [BitConverter]::ToInt32($bytes, 0x3C)
      if ([BitConverter]::ToUInt16($bytes, $pe + 0x5C) -ne 2) { throw 'ShinScan.exe would open a console window' }
    }
  }
  $test = Join-Path $out 'start-test'
  if (Test-Path $test) { Remove-Item -Recurse -Force $test }
  New-Item -ItemType Directory -Force "$test/prefs", "$test/folder" | Out-Null
  $vars = @{ SHINSCAN_DEMO = 'glass'; SHINSCAN_FOLDER = "$test/folder"; RUNE_PREFS_DIR = "$test/prefs" }
  try {
    foreach ($k in $vars.Keys) { [Environment]::SetEnvironmentVariable($k, $vars[$k]) }
    & "$dir/ShinScan.exe" --snap "$test/window.png" --size 1280x800 --at 2 2>&1 | ForEach-Object { "$_" } | Select-Object -Last 5
  } finally { foreach ($k in $vars.Keys) { [Environment]::SetEnvironmentVariable($k, $null) } }
  if (!(Test-Path "$test/window.png") -or (Get-Item "$test/window.png").Length -lt 50kb) { throw 'The packaged app did not draw its window' }

  $zip = "$out/$name.zip"
  if (Test-Path $zip) { Remove-Item $zip }
  Compress-Archive -Path $dir -DestinationPath $zip -CompressionLevel Optimal
  Get-ChildItem $dir | ForEach-Object { '{0,-22} {1,8:N1} MB' -f $_.Name, ($_.Length / 1MB) }
  '{0,-22} {1,8:N1} MB' -f 'zip', ((Get-Item $zip).Length / 1MB)
} finally { Pop-Location }
