# Changelog

All notable changes to jingra are listed here. The project follows
[semantic versioning](https://semver.org/). While the major version is 0, the command line and
configuration format may still change between minor versions.

## 0.4.2 - 2026-12-04

### Changed

- The quantization report (`benchmarks/quantization/results/report.html`) is regenerated with the
  responsive layout: the chart fills its container, redraws when the layout changes, and the
  summary table scrolls on narrow screens. The numbers are unchanged. The jingra binary is
  unchanged apart from the version number.

## 0.4.1 - 2026-12-04

### Changed

- `benchmarks/quantization` refuses inputs that would give a wrong result without warning: the
  shipped example next to your own files, and golden folders that mix the benchmark's answers
  with your labels. Your data can live outside the clone with `DATA_DIR`, `QUERIES_DIR` and
  `GOLDEN_DIR`. The run prints the number of settings before the sweep starts.
- The quantization report's chart resizes with its container, the stacked layout uses the full
  width, and the summary table scrolls on narrow screens.

## 0.4.0 - 2026-12-02

### Added

- `benchmarks/quantization`: a bring-your-own-data benchmark that compares full precision with every
  Qdrant quantization method (scalar, TurboQuant 1 to 8 bits, binary 1 to 2 bits and
  asymmetric, product) and compressed storage types (`float16`, `turbo16`, `turbo8`,
  `turbo4`) on your own vectors. Put vectors in `data/` and `queries/`, edit
  `experiment.yaml`, and run one command; golden answers are computed by brute force unless
  you supply your own. Ships with a 1536-dimension example and runs only in Docker. Results
  include `report.html`, a self-contained interactive page for filtering variants, switching
  between throughput and latency, and inspecting the settings behind every point.
- Query templates can sweep `rescore` and `ignore` with `{{param}}` placeholders, like
  `oversampling` and `hnsw_ef`.
- `report.datasets` limits a report to some datasets, and `report.title` prefixes the chart
  captions, so one run can write several focused charts.
- Charts use 16 colors and change the marker shape when they run out, so charts with many
  series stay readable.

### Changed

- `rescore: false` in a query template is now sent to Qdrant on its own. Before, quantization
  settings were only sent when `oversampling` was also set, so a template with only
  `rescore: false` silently searched with Qdrant's default rescoring. Templates without a
  `rescore` key behave exactly as before.
- The pinned Qdrant version (`engine-versions/.qdrant`) moves from 1.18.0 to 1.20.3. It is used
  by the integration tests, the demos and the GloVe benchmark, whose published results were
  measured again on 1.20.3.

## 0.3.0 - 2026-11-17

First release of the Rust rewrite. jingra is a benchmarking tool for vector search engines,
rewritten in Rust from the earlier Java tool, whose last version was 0.2.3. This release
continues the numbering from there, but it is a different program: the commands and the
configuration format are not compatible with the Java 0.2.x line, and only Qdrant is supported.
The engine interface is designed so other engines can be added.

### Added

- Three commands driven by one YAML configuration file:
  - `jingra load` creates a collection and ingests a Parquet or NDJSON dataset in parallel.
  - `jingra bench` runs warmup and measured rounds across a grid of query parameters and records
    recall, precision, F1, MRR, latency percentiles (client and server side), and throughput.
  - `jingra report` reads results back and writes a CSV plus recall vs throughput and recall vs
    latency charts, with one Pareto frontier per index build.
- Results are stored through `object_store`, so `results_uri` can be a local folder (such as
  `file://./results`) or an S3, GCS, or Azure Blob location. This lets `bench` run as a
  Kubernetes Job and keep its results after the pod is gone.
- A reproducible example in `benchmarks/glove-100-hnsw`: a sweep of Qdrant HNSW build
  parameters and query settings on the GloVe-100 dataset, run with one command that needs only
  Docker.
- `load.recreate_existing_index: false` to make `load` refuse to delete an existing index.
- `jingra --version`.

### Behavior worth knowing

- `load` deletes and recreates the target collection by default.
- `load` retries only transient errors (timeouts, dropped connections), a bounded number of
  times, and stops after the first batch that fails for good.
- `bench` fails the whole run if any query fails, rather than recording a partial result.
- Running `bench` again with the same `run_id` adds results; `report` uses the latest for each
  parameter set.
- A private certificate authority can be trusted with the `SSL_CERT_FILE` environment variable.

### Known limitations

- Qdrant is the only supported engine.
- Skipping TLS certificate verification (for self-signed certificates) is not supported.
- The Docker image is not published. Build it yourself with `make docker-build`, or build the
  binary with `make build`.
- Test coverage is about 94% of lines. The benchmark scripts and cloud storage backends are not
  covered by automated tests.
