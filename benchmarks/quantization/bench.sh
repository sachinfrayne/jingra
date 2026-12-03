#!/usr/bin/env bash
# Runs inside the jingra container: executes the steps prepare.py wrote to $WORK/steps.txt
#   load <config>    create the collection for a variant and ingest the vectors
#   bench <config>   run the query sweep for that variant
#   check <config>   exact search on plain float32 vectors; must reproduce the golden answers
#   ceiling <config> the same exact search, only reported: used with your own golden labels,
#                    which exact search is not expected to reproduce
#   report <config>  write a chart group (CSV and SVG charts)
set -euo pipefail

JINGRA="${JINGRA:-/app/jingra}"
WORK="${WORK:-/work}"
export QDRANT_URL="${QDRANT_URL:-http://127.0.0.1:6334}"

host_port="${QDRANT_URL#*://}"
qdrant_host="${host_port%%:*}"

# Plain bash TCP + HTTP so no curl is needed in this image.
qdrant_ready() (
  exec 3<>"/dev/tcp/$qdrant_host/6333" || exit 1
  printf 'GET /healthz HTTP/1.0\r\n\r\n' >&3
  grep -q " 200 " <&3
)

echo "waiting for Qdrant at $qdrant_host ..."
deadline=$((SECONDS + 120))
until qdrant_ready 2>/dev/null; do
  [ "$SECONDS" -lt "$deadline" ] || { echo "Qdrant did not become ready within 120s" >&2; exit 1; }
  sleep 2
done

cd "$WORK"
[ -f steps.txt ] || { echo "no $WORK/steps.txt: the prepare step has not run" >&2; exit 1; }
rm -rf results report   # a stale run under the same run_id would otherwise mix into the report

# Prints the 'recall' column of the first data row of a jingra comparison.csv.
recall_of() {
  awk -F, 'NR==1 { for (i = 1; i <= NF; i++) if ($i == "recall") col = i; next }
           NR==2 { print $col; exit }' "$1"
}

while read -r action cfg; do
  [ -n "$action" ] || continue
  case "$action" in
    load)   echo "=== load:  $cfg ===";  "$JINGRA" load "$cfg" ;;
    bench)  echo "=== bench: $cfg ===";  "$JINGRA" bench "$cfg" ;;
    report) echo "=== report: $cfg ==="; "$JINGRA" report "$cfg" ;;
    check)
      echo "=== sanity check: exact search must match the golden answers ==="
      "$JINGRA" bench "$cfg"
      "$JINGRA" report configs/report-sanity.yaml
      recall="$(recall_of report/sanity/comparison.csv)"
      if ! awk -v r="$recall" 'BEGIN { exit !(r >= 0.999) }'; then
        echo "Sanity check FAILED: exact search reached recall ${recall:-unknown}, expected 1.0." >&2
        echo "The golden answers do not match the data and queries (wrong files in golden/," >&2
        echo "or a different distance than the one they were computed with). Fix that first:" >&2
        echo "every other number would be measured against wrong answers." >&2
        exit 1
      fi
      echo "Sanity check passed: exact search recall $recall."
      ;;
    ceiling)
      echo "=== exact search against your own golden answers ==="
      "$JINGRA" bench "$cfg"
      "$JINGRA" report configs/report-sanity.yaml
      echo "Exact search reaches recall $(recall_of report/sanity/comparison.csv) against your golden answers:"
      echo "that is the best any variant can reach."
      ;;
    *) echo "unknown step '$action' in steps.txt" >&2; exit 1 ;;
  esac
done < steps.txt

echo "Done. Charts and CSV: $WORK/report"
