#!/usr/bin/env bash
# G1 bench: one run per call. Usage: bench.sh VARIANT MODE [SECS]
cd "$(dirname "$0")"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w run_g1.ps1)" -Exe "$(cygpath -w target/release/rune-g1.exe)" -EnvPairs "SCANLAB_BENCH=${3:-5};SCANLAB_BENCH_MODE=$2;SCANLAB_G1=$1;$4" -WaitExit -NoTop 2>&1 | grep -E "frames=|mean|first|g1|re-restored|GPU setup|upload"
