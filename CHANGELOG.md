# Changelog

All notable changes to jingra are listed here. jingra follows
[semantic versioning](https://semver.org/).

## Unreleased

## 1.0.0

A new design of jingra, with a new experiment file format, commands and results schema. It is
not compatible with earlier versions' configuration files.

### Added

- One experiment file describes everything: builds (HNSW, quantization, storage type and any
  other collection option, passed to Qdrant unchanged), sweeps of query settings, ingest and
  measurement options, results location and report.
- Settings that cannot differ are not measured twice: oversampling only with rescoring, no
  `hnsw_ef` sweep for exact search, and no quantization settings for builds without
  quantization.
- Profiles: named overrides in the file, picked with `--profile`, such as a quick subset.
- Commands `check`, `ingest`, `measure`, `run` and `report`.
- Vectors from Parquet (float32, float16, float64) or JSON Lines, single files, folders or URLs;
  ids as integers, UUIDs or any string.
- Correct answers from a column in the queries file or a separate JSON Lines file.
- Results as append-only JSON Lines records in a local folder, S3, GCS or Azure; re-runs never
  overwrite.
- Reports: `results.csv`, `summary.md` with the fastest setting at a target recall, and recall
  vs throughput and recall vs p99 latency charts (SVG and PNG) with Pareto frontiers, per group
  as well.
- `demos/quickstart`, and the GloVe-100 and quantization benchmarks on the new format.
