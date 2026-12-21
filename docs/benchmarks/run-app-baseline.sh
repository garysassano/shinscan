#!/usr/bin/env bash
# Reproducible whole-app release benchmark driver (Linux / WSL).
# Exercises the real shinscan-devices Registry, app jobs, binder, original verifier, and exporters.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TRIALS=3
TAG="baseline"
MAX_RSS_MIB=4500
OUT_DIR=""
QUICK=0

while [[ $# -gt 0 ]]; do
	case "$1" in
	--trials)
		TRIALS="$2"; shift 2
		;;
	--tag)
		TAG="$2"; shift 2
		;;
	--max-rss-mib)
		MAX_RSS_MIB="$2"; shift 2
		;;
	--out)
		OUT_DIR="$2"; shift 2
		;;
	--quick)
		QUICK=1; shift
		;;
	*)
		echo "Unknown option: $1" >&2; exit 2
		;;
	esac
done

if [[ -z "$OUT_DIR" ]]; then
	OUT_DIR="$ROOT/docs/benchmarks/results"
fi
mkdir -p "$OUT_DIR"

export RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-3}"

echo "== Building release app_bench example =="
(
	cd "$ROOT/shinscan"
	if command -v systemd-run >/dev/null 2>&1 && systemd-run --user --scope -q true 2>/dev/null; then
		systemd-run --user --scope -q -p MemoryMax=6G -p MemorySwapMax=0 \
			cargo build --release --locked --example app_bench -j 4
	else
		cargo build --release --locked --example app_bench -j 4
	fi
)

BIN="$ROOT/shinscan/target/release/examples/app_bench"
if [[ ! -x "$BIN" ]]; then
	echo "Expected binary not found: $BIN" >&2
	exit 1
fi

GIT_REV="$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
RUNE_REV="$(git -C "$ROOT/third_party/rune" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
RUST_VER="$(rustc --version)"
CPU_MODEL="$(awk -F: '/model name/{gsub(/^[ \t]+/, "", $2); print $2; exit}' /proc/cpuinfo 2>/dev/null || uname -m)"
RAM_MIB="$(awk '/MemTotal:/{printf "%d", $2/1024}' /proc/meminfo 2>/dev/null || echo 0)"
KERNEL="$(uname -srm)"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"

RAW_JSON="$OUT_DIR/${TAG}-${STAMP}.jsonl"
CSV_OUT="$OUT_DIR/${TAG}-${STAMP}.csv"

cat >"$RAW_JSON" <<EOF
{"type":"meta","tag":"$TAG","timestamp_utc":"$STAMP","git_rev":"$GIT_REV","rune_rev":"$RUNE_REV","rustc":"$RUST_VER","kernel":"$KERNEL","cpu":"$CPU_MODEL","ram_mib":$RAM_MIB,"rayon_threads":$RAYON_NUM_THREADS,"max_rss_mib":$MAX_RSS_MIB}
EOF

printf '%s\n' \
	'scenario,trial,pages,dpi,duplex,profile,cutoff_page,fixture_hash,first_usable_ms,first_verified_ms,final_save_ms,capture_peak_rss_mib,capture_priv_mib,idle_rss_mib,idle_tracked_mib,edit_p95_ms,zoom_p95_ms,gpu_est_mib,export_bytes,export_ms,export_delta_rss_mib,peak_disk_mib,ext_peak_rss_mib,ext_peak_priv_mib' \
	>"$CSV_OUT"

run_case() {
	local name="$1"
	local trials_for_case="$2"
	shift 2
	local extra_args=("$@")

	for ((t = 1; t <= trials_for_case; t++)); do
		local work
		work="$(mktemp -d "${TMPDIR:-/tmp}/shinscan-bench-${name}-t${t}-XXXXXX")"
		local prefs="$work/prefs"
		mkdir -p "$prefs"
		local out_file="$work/out.json"

		RUNE_PREFS_DIR="$prefs" systemd-run --user --scope -q -p MemoryMax=5G -p MemorySwapMax=0 \
			"$BIN" \
			--scenario "$name" \
			--work-dir "$work" \
			--max-rss-mib "$MAX_RSS_MIB" \
			"${extra_args[@]}" >"$out_file" &
		local pid=$!

		local ext_peak_rss_kb=0
		local ext_peak_priv_kb=0
		while kill -0 "$pid" 2>/dev/null; do
			if [[ -r "/proc/$pid/status" ]]; then
				local hwm rss
				hwm="$(awk '/VmHWM:/{print $2}' "/proc/$pid/status" 2>/dev/null || echo 0)"
				rss="$(awk '/VmRSS:/{print $2}' "/proc/$pid/status" 2>/dev/null || echo 0)"
				((hwm > ext_peak_rss_kb)) && ext_peak_rss_kb="$hwm"
				((rss > ext_peak_rss_kb)) && ext_peak_rss_kb="$rss"
			fi
			if [[ -r "/proc/$pid/smaps_rollup" ]]; then
				local priv
				priv="$(awk '/Private_Dirty:/{d=$2} /Private_Clean:/{c=$2} END{print d+c+0}' "/proc/$pid/smaps_rollup" 2>/dev/null || echo 0)"
				((priv > ext_peak_priv_kb)) && ext_peak_priv_kb="$priv"
			fi
			sleep 0.01
		done
		wait "$pid"

		local ext_rss_mib ext_priv_mib
		ext_rss_mib="$(awk -v k="$ext_peak_rss_kb" 'BEGIN{printf "%.1f", k/1024.0}')"
		ext_priv_mib="$(awk -v k="$ext_peak_priv_kb" 'BEGIN{printf "%.1f", k/1024.0}')"

		local line
		line="$(jq -c --argjson trial "$t" --argjson er "$ext_rss_mib" --argjson ep "$ext_priv_mib" \
			'. + {type:"run", trial:$trial, ext_peak_rss_mib:$er, ext_peak_priv_mib:$ep}' "$out_file")"
		printf '%s\n' "$line" >>"$RAW_JSON"

		printf '%s\n' "$line" | jq -r '[
      .scenario.name,
      .trial,
      .scenario.pages,
      .scenario.dpi,
      .scenario.duplex,
      .scenario.profile,
      (.cutoff.at_page // ""),
      .fixture_batch_hash,
      (.phases.capture.first_usable_ms // ""),
      (.phases.capture.first_verified_ms // ""),
      (.phases.capture.final_save_ms // ""),
      (.phases.capture.peak_rss_mib // ""),
      (.phases.capture.private_mib // ""),
      (.phases.idle.rss_mib // ""),
      ((.phases.idle.tracked_bytes_by_owner.total // 0) / 1048576 * 10 | round / 10),
      (.phases.edit.p95_ms // ""),
      (.phases.zoom.p95_ms // ""),
      ((.phases.zoom.gpu_residency_est_bytes // 0) / 1048576 * 10 | round / 10),
      (.phases.export.export_bytes // ""),
      (.phases.export.elapsed_ms // ""),
      (.phases.export.export_delta_rss_mib // ""),
      ((.phases.capture.disk_peak_bytes // 0) / 1048576 * 10 | round / 10),
      .ext_peak_rss_mib,
      .ext_peak_priv_mib
    ] | @csv' >>"$CSV_OUT"

		echo "  [$name trial $t/$trials_for_case] ext_rss=${ext_rss_mib}MiB ext_priv=${ext_priv_mib}MiB hash=$(printf '%s' "$line" | jq -r '.fixture_batch_hash') cutoff=$(printf '%s' "$line" | jq -r '.cutoff.at_page // "none"')"
		rm -rf "$work"
	done
}

echo "== Running whole-app benchmark suite (tag=$TAG, trials=$TRIALS, max_rss=${MAX_RSS_MIB}MiB) =="

# Representative 1-page profiles (3 trials each)
run_case "p1_300_mixed" "$TRIALS" --pages 1 --dpi 300 --profile mixed
run_case "p1_300_gray8" "$TRIALS" --pages 1 --dpi 300 --profile gray8
run_case "p1_300_gray16" "$TRIALS" --pages 1 --dpi 300 --profile gray16
run_case "p1_300_rgb16" "$TRIALS" --pages 1 --dpi 300 --profile rgb16
run_case "p1_300_unequal" "$TRIALS" --pages 1 --dpi 300 --profile unequal
run_case "p1_600_rgb8" "$TRIALS" --pages 1 --dpi 600 --profile rgb8
run_case "p1_600_rgb16" "$TRIALS" --pages 1 --dpi 600 --profile rgb16

# Multi-page simplex & duplex batches
run_case "p10_300_simplex" "$TRIALS" --pages 10 --dpi 300 --profile mixed
run_case "p10_300_duplex" "$TRIALS" --pages 10 --dpi 300 --duplex --profile mixed
run_case "p10_600_simplex" "$TRIALS" --pages 10 --dpi 600 --profile mixed
run_case "p10_600_slowdisk" 1 --pages 10 --dpi 600 --profile rgb8 --slow-disk-ms 80

if [[ "$QUICK" -eq 0 ]]; then
	run_case "p50_300_simplex" 1 --pages 50 --dpi 300 --profile mixed
	run_case "p50_300_duplex" 1 --pages 50 --dpi 300 --duplex --profile mixed
	run_case "p50_600_simplex" 1 --pages 50 --dpi 600 --profile mixed
	run_case "p50_600_duplex" 1 --pages 50 --dpi 600 --duplex --profile mixed
	run_case "p1_1200_stress" 1 --pages 1 --dpi 1200 --profile stress1200
fi

echo "== Done =="
echo "Raw JSONL: $RAW_JSON"
echo "CSV:       $CSV_OUT"
