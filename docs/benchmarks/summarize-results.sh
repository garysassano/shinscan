#!/usr/bin/env bash
# Summarize a whole-app benchmark JSONL file into a Markdown table with median and range.
set -euo pipefail

if [[ $# -lt 1 ]]; then
	echo "Usage: $0 <results.jsonl>" >&2
	exit 2
fi

FILE="$1"
if [[ ! -f "$FILE" ]]; then
	echo "Not found: $FILE" >&2
	exit 1
fi

jq -r 'select(.type == "meta") | "**Tag:** `\(.tag)` · **Git:** `\(.git_rev)` · **Rune:** `\(.rune_rev)` · **Rust:** `\(.rustc)` · **CPU:** \(.cpu) · **RAM:** \(.ram_mib) MiB · **Rayon threads:** \(.rayon_threads) · **Safe RSS cutoff:** \(.max_rss_mib) MiB"' "$FILE"
echo
echo '| Scenario | Trials | Pages (deliv/req) | Cutoff | Hash | First usable ms | Final save ms | Peak RSS MiB (med [range]) | Peak Priv MiB | Idle tracked MiB | Export delta MiB | Export bytes |'
echo '| --- | ---: | --- | --- | --- | ---: | ---: | --- | ---: | ---: | ---: | ---: |'

jq -rs '
  def med:
    sort | if length == 0 then 0
    elif length % 2 == 1 then .[length / 2 | floor]
    else ((.[length / 2 - 1] + .[length / 2]) / 2 * 10 | round / 10)
    end;
  def fmt_range:
    if length == 1 then "\(.[0])"
    else "\(med) [\(min)–\(max)]"
    end;
  map(select(.type == "run"))
  | group_by(.scenario.name)
  | map({
      name: .[0].scenario.name,
      trials: length,
      req: .[0].scenario.pages,
      deliv: (map(.phases.capture.pages_delivered) | min),
      cutoff: (map(.cutoff.at_page // null) | map(select(. != null)) | first // null),
      hashes: (map(.fixture_batch_hash) | unique),
      first_usable: (map(.phases.capture.first_usable_ms // 0) | med),
      final_save: (map(.phases.capture.final_save_ms // 0) | med),
      peak_rss: (map([.ext_peak_rss_mib, .phases.capture.peak_rss_mib, .phases.edit.peak_rss_mib] | max) | fmt_range),
      peak_priv: (map(.ext_peak_priv_mib) | med),
      idle_tracked: (map((.phases.idle.tracked_bytes_by_owner.total // 0) / 1048576 * 10 | round / 10) | med),
      exp_delta: (map(.phases.export.export_delta_rss_mib // 0) | med),
      exp_bytes: (map(.phases.export.export_bytes // 0) | med)
    })
  | .[]
  | "| `\(.name)` | \(.trials) | \(.deliv)/\(.req) | \(if .cutoff then "p\(.cutoff)" else "—" end) | `\(if (.hashes | length) == 1 then .hashes[0] else "MISMATCH" end)` | \(.first_usable) | \(.final_save) | \(.peak_rss) | \(.peak_priv) | \(.idle_tracked) | \(.exp_delta) | \(.exp_bytes) |"
' "$FILE"
