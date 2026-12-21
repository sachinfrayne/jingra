#!/usr/bin/env bash
# Runs inside the jingra container (or natively, see README): ingest and measure every build,
# then report. Expects work/experiment.yaml written by prepare.sh.
set -euo pipefail

JINGRA="${JINGRA:-jingra}"
WORK="${WORK:-/work}"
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

echo "waiting for Qdrant at $qdrant_host:$qdrant_port ..."
deadline=$((SECONDS + 120))
until qdrant_ready 2>/dev/null; do
  [ "$SECONDS" -lt "$deadline" ] || { echo "Qdrant did not become ready within 120s" >&2; exit 1; }
  sleep 2
done

cd "$WORK"
# A fresh run id per invocation, so results of an earlier sweep never mix into this report.
run="glove100-$(date -u +%Y%m%dT%H%M%SZ)"
"$JINGRA" run experiment.yaml --run "$run"
"$JINGRA" report experiment.yaml --run "$run"
echo "Done. Charts and CSV: $WORK/report"
