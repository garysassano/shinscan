#!/usr/bin/env bash
# Spike 2 benchmark: every framework, both modes, window kept restored (not minimized).
S="$(cd "$(dirname "$0")" && pwd)"
cd /c/Users/Gary/Desktop/SCAN-LAB/spikes
for n in egui rune iced slint gpui gpuice; do
  for m in anim ui; do
    echo "### $n $m"
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$S/run_top.ps1" -Exe "$(cygpath -w "$n-viewer/target/release/$n-viewer.exe")" -EnvPairs "SCANLAB_BENCH=10;SCANLAB_BENCH_MODE=$m" -WaitExit -NoTop 2>&1 | grep -E "frames=|mean|memory|re-restored|first"
  done
done
