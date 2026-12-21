#!/usr/bin/env bash
# Runs the quantization experiment entirely in containers: nothing but Docker (or Podman) is
# needed on the host.
#
#   benchmarks/quantization/run.sh          every build and setting in experiment.yaml
#   benchmarks/quantization/run.sh quick    the quick profile in experiment.yaml
#   benchmarks/quantization/run.sh NAME     any other profile in experiment.yaml
#   benchmarks/quantization/run.sh test     the prepare step's unit tests
#
# Results land in benchmarks/quantization/work/report (summary.md, report.html, and jingra's
# CSV and charts in jingra/).
# Your own folders can live anywhere: DATA_DIR, QUERIES_DIR and GOLDEN_DIR override the defaults.
# CONTAINER=podman uses "podman compose". COMPOSE overrides the whole command, for example
# COMPOSE="docker-compose" for the standalone Compose binary.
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
CONTAINER="${CONTAINER:-docker}"
COMPOSE="${COMPOSE:-$CONTAINER compose}"

if ! command -v "${COMPOSE%% *}" >/dev/null 2>&1 || ! $COMPOSE version >/dev/null 2>&1; then
  echo "error: '$COMPOSE' not found. Install Docker with Compose (https://docs.docker.com/compose/install/)," >&2
  echo "or set CONTAINER=podman or COMPOSE to the compose command you have." >&2
  exit 1
fi

case "${1:-}" in
  "") export PROFILE="" ;;
  test) ;;
  -*|*/*|*" "*) echo "usage: run.sh [quick|PROFILE|test]" >&2; exit 2 ;;
  *) export PROFILE="$1" ;;
esac

# The Qdrant version is qdrant.version in experiment.yaml, in block or flow style:
#   qdrant:                     qdrant: { version: 1.20.3 }
#     version: 1.20.3
QDRANT_VERSION="$(awk '
  /^qdrant:/ {
    inq = 1
    if (match($0, /version:[ ]*["\047]?[0-9][^ ,}"\047]*/)) {
      v = substr($0, RSTART, RLENGTH); sub(/version:[ ]*["\047]?/, "", v); print v; exit
    }
    next
  }
  inq && /^[^ #]/ { inq = 0 }
  inq && /^[ ]+version:/ {
    v = $0; sub(/^[ ]+version:[ ]*/, "", v); sub(/[ ]*#.*$/, "", v); gsub(/["\047 ]/, "", v); print v; exit
  }
' experiment.yaml)"
if [ -z "$QDRANT_VERSION" ]; then
  echo "error: experiment.yaml has no qdrant.version" >&2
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

echo "=== prepare (Qdrant $QDRANT_VERSION${PROFILE:+, profile $PROFILE}) ==="
$COMPOSE run --rm --build prepare
echo "=== benchmark ==="
$COMPOSE run --rm --build bench
echo "=== summary ==="
$COMPOSE run --rm prepare /app/summarize.py /work
echo
echo "Results: $PWD/work/report"
