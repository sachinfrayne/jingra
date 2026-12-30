#!/usr/bin/env bash
# Runs inside the jingra container, after experiments.py: loads each model's vectors, then
# measures them twice. "relevance" is exact search against the expert labels, "agreement" is
# HNSW (and exact, as a check) against brute force. Then writes jingra's own report.
set -euo pipefail

cd "${OUT:?}/jingra"
while read -r model; do
  jingra run "$model/relevance.yaml" --run relevance
  jingra measure "$model/agreement.yaml" --run agreement
done < models.txt
for run in relevance agreement; do
  jingra report all.yaml --run "$run" --out "../report/jingra/$run"
done
