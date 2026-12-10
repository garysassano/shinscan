#!/usr/bin/env bash
# G3 startup run, one at a time. Usage: run.sh EXE "ENV=..;ENV2=.." 
cd "$(dirname "$0")"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w run_g3.ps1)" -Exe "$(cygpath -w "$1")" -EnvPairs "$2" -WaitExit -NoTop 2>&1 | grep -vE "^found|^after restore"
