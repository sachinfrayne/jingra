#!/usr/bin/env bash
# Runs inside the jingra container, after the prepare step wrote these files into $WORK:
#   experiment.yaml   every build and the sweep, for `jingra run` and `jingra report`
#   sanity.yaml       exact search on plain float32 vectors, against the golden answers
#   bench.env         RUN_NAME, PROFILE, SANITY_COMMAND (measure or run), SANITY_MODE (check or ceiling)
#
# Steps: wait for Qdrant, run every build, run the sanity check, then write the report.
# With computed golden answers the sanity check must reach recall 0.999 or the run fails. With
# your own labels its recall is only reported, as the best any build can reach.
set -euo pipefail

JINGRA="${JINGRA:-jingra}"
WORK="${WORK:-/work}"
# REST URL. jingra derives the gRPC URL (port 6334) from it unless QDRANT_GRPC_URL is set.
export QDRANT_URL="${QDRANT_URL:-http://127.0.0.1:6333}"

host_port="${QDRANT_URL#*://}"
host_port="${host_port%%/*}"
qdrant_host="${host_port%%:*}"
qdrant_port="${host_port##*:}"
[ "$qdrant_port" = "$host_port" ] && qdrant_port=6333

# Plain bash TCP + HTTP so no curl is needed in this image.
qdrant_ready() (
  exec 3<>"/dev/tcp/$qdrant_host/$qdrant_port" || exit 1
  printf 'GET /readyz HTTP/1.0\r\n\r\n' >&3
  grep -q " 200 " <&3
)

if [ "${QDRANT_URL%%://*}" = "https" ]; then
  echo "QDRANT_URL is https: skipping the readiness probe, jingra connects directly."
else
  echo "waiting for Qdrant at $qdrant_host:$qdrant_port ..."
  deadline=$((SECONDS + 120))
  until qdrant_ready 2>/dev/null; do
    [ "$SECONDS" -lt "$deadline" ] || { echo "Qdrant did not become ready within 120s" >&2; exit 1; }
    sleep 2
  done
fi

cd "$WORK"
for f in experiment.yaml sanity.yaml bench.env; do
  [ -f "$f" ] || { echo "no $WORK/$f: the prepare step has not run" >&2; exit 1; }
done
# shellcheck source=/dev/null
. ./bench.env
# Records of an earlier run under the same run id would otherwise mix into this report.
rm -rf results report

profile=()
[ -n "${PROFILE:-}" ] && profile=(--profile "$PROFILE")
sanity_run="$RUN_NAME-sanity"

# Prints the 'recall' column of the first data row of a jingra results.csv.
recall_of() {
  awk -F, 'NR==1 { for (i = 1; i <= NF; i++) if ($i == "recall") col = i; next }
           NR==2 { print $col; exit }' "$1"
}

echo "=== benchmark: every build${PROFILE:+ (profile $PROFILE)} ==="
"$JINGRA" run experiment.yaml ${profile[@]+"${profile[@]}"}

echo "=== exact search on plain float32 vectors ==="
# `measure` reuses the float32 collection `run` just loaded (same name, same build). Without a
# plain float32 build, sanity.yaml has its own build and `run` loads it first.
if ! "$JINGRA" "$SANITY_COMMAND" sanity.yaml --run "$sanity_run"; then
  [ "$SANITY_COMMAND" = measure ] || exit 1
  echo "The float32 collection is not there to measure: loading it again for the check."
  "$JINGRA" run sanity.yaml --run "$sanity_run"
fi
"$JINGRA" report sanity.yaml --run "$sanity_run"
recall="$(recall_of report/sanity/results.csv)"

if [ "$SANITY_MODE" = "check" ]; then
  if ! awk -v r="$recall" 'BEGIN { exit !(r != "" && r >= 0.999) }'; then
    echo "Sanity check FAILED: exact search reached recall ${recall:-unknown}, expected 1.0." >&2
    echo "The golden answers do not match the data and queries (wrong files in golden/," >&2
    echo "or a different distance than the one they were computed with). Fix that first:" >&2
    echo "every other number was measured against wrong answers." >&2
    exit 1
  fi
  echo "Sanity check passed: exact search recall $recall."
else
  echo "Exact search reaches recall $recall against your golden answers:"
  echo "that is the best any build can reach."
fi

echo "=== report ==="
"$JINGRA" report experiment.yaml ${profile[@]+"${profile[@]}"}
echo "Done. jingra's CSV, summary and charts: $WORK/report/jingra"
