# jingra

Measure recall against speed for Qdrant. Describe the collection builds and query settings you
want to compare in one YAML file; jingra loads each build, runs your queries against every
setting, scores the answers against the correct ones, and draws the trade-off.

![Recall vs throughput on GloVe-100](benchmarks/glove-100-hnsw/results/recall_vs_qps.svg)

- **Builds:** any HNSW graph, quantization (scalar, binary, product, TurboQuant) or storage type.
  Options go to Qdrant unchanged, so anything in the Qdrant docs works.
- **Settings:** sweeps of `hnsw_ef`, `oversampling`, `rescore`, `exact` and more, combined for
  you, without settings that cannot differ.
- **Results:** recall, precision, F1, MRR, client and server latency percentiles, and
  throughput, stored as JSON Lines locally or in S3, GCS or Azure.
- **Report:** a CSV, a summary table at your target recall, and recall vs throughput and
  recall vs p99 charts with each build's Pareto frontier.

## Install

jingra is built from source. You need Rust (the pinned version installs itself through
`rustup`).

```bash
git clone https://github.com/sachinfrayne/jingra && cd jingra
make build                 # or: cargo build --release
target/release/jingra --version
```

Or as a container: `make docker` (with Podman: `make docker CONTAINER=podman`).

## Quickstart

[`demos/quickstart`](demos/quickstart/) makes a small synthetic dataset, starts Qdrant in a
container, compares three builds and writes a report:

```bash
cd demos/quickstart
make quick        # one build, two settings: about a minute
make              # three builds, a few minutes
open work/report/recall_vs_qps.svg
```

## The experiment file

```yaml
name: my-experiment
distance: cosine
top_k: 10

corpus:  { path: data/vectors.parquet, id: id, vector: vector }
queries: { path: data/queries.parquet, vector: vector, truth: neighbors }

builds:
  - { name: float32 }
  - { name: m32, hnsw: { m: 32, ef_construct: 200 } }
  - { name: binary-2bit, quantization: { binary: { encoding: two_bits } } }

sweep:
  hnsw_ef: [32, 64, 128, 256]
  oversampling: [1.0, 2.0]
  rescore: [true, false]

results: file://./results
report: { out: ./report, target_recall: 0.95 }
```

Every key, its default and what it does is in [SPEC.md](SPEC.md#2-the-experiment-file).
`jingra check experiment.yaml` validates a file and lists every problem at once, without
contacting Qdrant.

- **Vectors:** Parquet or JSON Lines, a single file, a folder, or an `http(s)` URL (downloaded
  once and cached). Ids can be integers, UUIDs or any string.
- **Correct answers:** a list column in the queries file, or a separate JSON Lines file of
  `{"query_id": ..., "neighbors": [...]}`. jingra does not compute them; the benchmark scripts
  in this repository show how.
- **Connection:** `QDRANT_URL` (REST) and `QDRANT_API_KEY`; gRPC uses `QDRANT_GRPC_URL`, or the
  REST URL with port 6334. HTTPS is verified against the system's certificates, plus
  `SSL_CERT_FILE` if set.

## Commands

```bash
jingra check   experiment.yaml              # validate only
jingra ingest  experiment.yaml              # create and load every build's collection
jingra measure experiment.yaml              # run every setting against every build
jingra run     experiment.yaml              # ingest then measure, one build at a time
jingra report  experiment.yaml              # results.csv, summary.md and charts
```

All take `--profile NAME` (named overrides in the file, such as a quick subset) and
`--build NAME` (repeatable). `measure`, `run` and `report` take `--run ID` (default: the
experiment name). Logging: `--log-level`, `-v`, or `RUST_LOG`.

**`ingest` replaces existing collections.** A collection that already exists is deleted and
created again, because a benchmark needs a known starting point. On a shared cluster, set
`ingest.replace: false` and jingra stops instead, deleting nothing. The corpus is read and
checked before Qdrant is contacted, so a wrong path never costs you a collection.

Measuring again with the same run id adds results next to the old ones; `report` uses the newest
result for each build and setting.

## Benchmarks

- [`benchmarks/glove-100-hnsw`](benchmarks/glove-100-hnsw/): HNSW build and query settings on
  GloVe-100 (1.18M vectors), reproducible with one command.
- [`benchmarks/quantization`](benchmarks/quantization/): every Qdrant quantization method and
  storage type on **your own** vectors, with an interactive report.

## Development

```bash
make unit          # unit tests
make integration   # integration tests against a throwaway Qdrant container (CONTAINER=podman works)
make lint          # rustfmt and clippy
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md).

## License

[MIT](LICENSE)
