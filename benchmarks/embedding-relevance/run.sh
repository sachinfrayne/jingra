#!/usr/bin/env bash
# Which embedding model finds the articles people were looking for?
#
#   benchmarks/embedding-relevance/run.sh quick        BM25 and two small models, all in containers
#   benchmarks/embedding-relevance/run.sh              BM25 and every model in models.json
#   benchmarks/embedding-relevance/run.sh full NAME... embed only these, then measure all so far
#   benchmarks/embedding-relevance/run.sh test         the unit tests
#
# The full run in two steps, to time the models with no containers running:
#
#   benchmarks/embedding-relevance/run.sh embed        check that the Mac is quiet, then embed.
#                                                      FRESH=1 first moves the old run aside,
#                                                      ANYWAY=1 goes on if the Mac is not quiet
#   benchmarks/embedding-relevance/run.sh measure      load, search and score what is embedded
#
# Hosted models (hosted.json), with keys from the environment or the .env at the top of the repo:
#
#   benchmarks/embedding-relevance/run.sh hosted plan  what it would use. Sends nothing
#   benchmarks/embedding-relevance/run.sh hosted trial 20 articles per model
#   benchmarks/embedding-relevance/run.sh hosted full  everything still missing
#   benchmarks/embedding-relevance/run.sh hosted time  the same small set to every model, for the timings
#   benchmarks/embedding-relevance/run.sh export       the finished hosted models as Parquet files to
#                                                      share, in work/parquet
#
# The full run embeds on this machine, because containers cannot use a Mac's GPU. It needs uv
# (https://docs.astral.sh/uv/) and downloads about 40 GB of models. No API key is needed
# for the local models.
# CONTAINER=podman uses "podman compose". COMPOSE overrides the whole command.
set -euo pipefail

cd "$(dirname "$0")"
ACTION="${1:-full}"
[ $# -gt 0 ] && shift
export PROFILE=full
export QDRANT_VERSION="${QDRANT_VERSION:-1.20.3}"
export HOST_UID="$(id -u)" HOST_GID="$(id -g)"
mkdir -p work results

venv() {
  command -v uv >/dev/null || { echo "error: this needs uv, see the top of run.sh" >&2; exit 1; }
  [ -x "work/$1/bin/python" ] || uv venv -q --python 3.12 "work/$1"
  uv pip install -q --python "work/$1/bin/python" -r "$2"
}
embed() {
  venv venv requirements-embed.txt
  # jina v2 ships its own model code, which needs an older transformers.
  venv venv-legacy requirements-embed-legacy.txt
  local failed=0
  work/venv/bin/python prepare/embed.py "$@" || failed=1
  work/venv-legacy/bin/python prepare/embed.py --legacy "$@" || failed=1
  return $failed
}

case "$ACTION" in
  embed)
    [ -f work/data/articles.jsonl ] || { echo "error: no data yet, run 'run.sh quick' once" >&2; exit 1; }
    venv venv requirements-embed.txt
    work/venv/bin/python prepare/machine.py ${ANYWAY:+--anyway}
    if [ -n "${FRESH:-}" ] && [ -d work/full/vectors ]; then
      old="work/full-$(date +%Y%m%d-%H%M%S)"
      cp work/full/machine.json work/machine.json
      mv work/full "$old"
      mkdir -p work/full
      mv work/machine.json work/full/machine.json
      echo "the old run is now in $old"
    fi
    embed "$@"
    exit ;;
  hosted)
    [ -f work/data/articles.jsonl ] || { echo "error: no data yet, run 'run.sh quick' once" >&2; exit 1; }
    if [ -f ../../.env ]; then set -a; . ../../.env; set +a; fi
    export OPENAI_API_KEY="${OPENAI_API_KEY:-${OPEN_AI_API_KEY:-}}"  # either spelling
    venv venv requirements-embed.txt
    work/venv/bin/python prepare/hosted.py "$@"
    exit ;;
  export)
    venv venv requirements-embed.txt
    work/venv/bin/python prepare/export.py "$@"
    exit ;;
esac

COMPOSE="${COMPOSE:-${CONTAINER:-docker} compose}"
if ! command -v "${COMPOSE%% *}" >/dev/null 2>&1 || ! $COMPOSE version >/dev/null 2>&1; then
  echo "error: '$COMPOSE' not found. Install Docker with Compose, or set CONTAINER=podman." >&2
  exit 1
fi
prepare() { $COMPOSE run --rm --no-deps prepare "$@"; }

case "$ACTION" in
  quick) export PROFILE=quick ;;
  full|measure) ;;
  test) $COMPOSE build -q prepare; prepare -m pytest -q -p no:cacheprovider tests; exit ;;
  *) echo "usage: run.sh [quick | full [MODEL...] | embed [MODEL...] | measure | hosted plan|trial|full|time [MODEL...] | export [MODEL...] | test]" >&2; exit 2 ;;
esac

cleanup() { $COMPOSE down -v --remove-orphans >/dev/null 2>&1 || true; }
trap cleanup EXIT

echo "=== build ==="
$COMPOSE build -q prepare bench
echo "=== data ==="
prepare data.py
if [ "$ACTION" = quick ]; then
  echo "=== embed ==="
  prepare embed.py potion-base-8M all-MiniLM-L6-v2
elif [ "$ACTION" = full ]; then
  echo "=== embed ==="
  embed "$@"
fi
echo "=== measure ==="
prepare experiments.py
$COMPOSE up -d --wait qdrant
prepare bm25.py
$COMPOSE run --rm --no-deps bench
prepare memory.py
echo "=== score ==="
prepare score.py
echo
echo "Results: $PWD/work/$PROFILE/report"
