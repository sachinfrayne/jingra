#!/usr/bin/env bash
# Runs the quantization experiment entirely in Docker: nothing but Docker is needed on the host.
#
#   benchmarks/quantization/run.sh          every variant and setting in experiment.yaml
#   benchmarks/quantization/run.sh quick    the quick: preset in experiment.yaml
#   benchmarks/quantization/run.sh test     the prepare step's unit tests
#
# Results land in benchmarks/quantization/work/report (summary.md, charts, CSV).
# Your own folders can live anywhere: DATA_DIR, QUERIES_DIR and GOLDEN_DIR override the defaults.
# Set COMPOSE="docker-compose" if you only have the standalone Compose binary.
set -euo pipefail

# Your own folders may live outside the clone. Resolve them to absolute paths before moving into
# this directory, so a relative path means what it says where you typed it.
for var in DATA_DIR QUERIES_DIR GOLDEN_DIR; do
  value="${!var:-}"
  if [ -n "$value" ]; then
    if [ ! -d "$value" ]; then
      echo "error: $var=$value is not a folder" >&2
      exit 2
    fi
    export "$var=$(cd "$value" && pwd)"
  fi
done

cd "$(dirname "$0")"
COMPOSE="${COMPOSE:-docker compose}"

if ! command -v "${COMPOSE%% *}" >/dev/null 2>&1 || ! $COMPOSE version >/dev/null 2>&1; then
  echo "error: '$COMPOSE' not found. Install Docker with Compose (https://docs.docker.com/compose/install/)." >&2
  exit 1
fi

case "${1:-}" in
  "") export QUICK=0 ;;
  quick) export QUICK=1 ;;
  test) ;;
  *) echo "usage: run.sh [quick|test]" >&2; exit 2 ;;
esac

QDRANT_VERSION="$(awk -F: '/^qdrant_version:/ { gsub(/[ "\047]/, "", $2); print $2 }' experiment.yaml)"
if [ -z "$QDRANT_VERSION" ]; then
  echo "error: experiment.yaml has no qdrant_version" >&2
  exit 1
fi
export QDRANT_VERSION
export HOST_UID="$(id -u)" HOST_GID="$(id -g)"
mkdir -p work

if [ "${1:-}" = "test" ]; then
  exec $COMPOSE run --rm --build prepare -m pytest -q /app/tests
fi

cleanup() { $COMPOSE down -v --remove-orphans >/dev/null 2>&1 || true; }
trap cleanup EXIT

echo "=== prepare (Qdrant $QDRANT_VERSION) ==="
$COMPOSE run --rm --build prepare
echo "=== benchmark ==="
$COMPOSE run --rm --build bench
echo "=== summary ==="
$COMPOSE run --rm prepare /app/summarize.py /work
echo
echo "Results: $PWD/work/report"
