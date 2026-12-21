# jingra specification

This document says what jingra does: its inputs, commands, outputs and guarantees. It does not
say how. The code is written from this document and from Qdrant's own API documentation.

## 1. Purpose

jingra measures how fast and how accurately a Qdrant deployment answers vector searches, across
many collection builds and query settings, and draws the trade-off as recall against speed.

One run of jingra:

1. loads a corpus of vectors into one Qdrant collection per **build** (a build is one set of
   collection settings: HNSW graph, quantization, storage type),
2. runs a set of query vectors against each build, once per **setting** (one combination of
   query-time parameters), several times over,
3. scores every result against known correct answers (the **truth**),
4. stores one **record** per build and setting,
5. turns the records into a CSV table and charts.

## 2. The experiment file

Everything is described in one YAML file. Paths in it are relative to the file's own folder.
Durations are written like `30s`, `15m`, `4h`. Unknown keys are an error, with the key's path
in the message, so a typo never silently falls back to a default.

```yaml
name: glove-hnsw                # required; names the run in records and reports

qdrant:
  url_env: QDRANT_URL           # env var holding the REST URL, default QDRANT_URL
  grpc_url_env: QDRANT_GRPC_URL # env var holding the gRPC URL, default QDRANT_GRPC_URL; if unset,
                                # the REST URL with port 6333 (or no port) replaced by 6334
  api_key_env: QDRANT_API_KEY   # env var holding the API key, default QDRANT_API_KEY (may be unset)
  version: 1.20.3               # optional; expected server version, warns if different
  collection_prefix: jingra     # optional; collection name is <prefix>-<name>-<build>

distance: cosine                # cosine | dot | euclid | manhattan
top_k: 10                       # results per query; an integer or a list, e.g. [10, 100]

corpus:
  path: data/vectors.parquet    # a file, a folder (every .parquet/.ndjson/.jsonl in it), or an http(s) URL
  id: id                        # field with the id
  vector: vector                # field with the vector

queries:
  path: queries/queries.parquet
  id: id                        # optional; row number if absent
  vector: vector
  truth: neighbors              # field with the list of correct ids, best first
  # or, instead of `truth`:
  # truth_file: golden/golden.jsonl   # JSON Lines: {"query_id": ..., "neighbors": [...]}
  limit: 1000                   # optional; use only the first N queries

hnsw: { m: 16, ef_construct: 100 }   # defaults for every build; Qdrant's defaults if absent

builds:                         # at least one; names unique
  - name: float32
    group: baseline             # optional label for reports (families)
  - name: m32
    hnsw: { m: 32, ef_construct: 200 }
  - name: scalar-int8
    group: scalar
    quantization: { scalar: { type: int8, quantile: 0.99 } }   # passed to Qdrant unchanged
  - name: f16
    group: datatype
    datatype: float16           # passed to Qdrant unchanged
    on_disk: true               # vectors on disk
    # any other Qdrant collection option, unchanged:
    # collection: { optimizers_config: { ... }, shard_number: 2 }

sweep:                          # each key a list; settings are their combinations
  hnsw_ef: [32, 64, 128]
  oversampling: [1.0, 2.0]
  rescore: [true, false]
  # also: ignore (skip quantization), exact (brute force), indexed_only

ingest:
  clients: 4                    # concurrent upload requests, default 4
  batch: 1000                   # points per request, default 1000
  queue: 8                      # batches held in memory, default 8
  retries: 10                   # per batch, transient errors only, default 10
  wait_indexed: 4h              # wait for Qdrant to finish indexing, default 4h; 0 = don't wait
  replace: true                 # false: refuse if the collection exists, default true

measure:
  workers: 4                    # concurrent queries, default 4
  warmup: 1                     # passes over all queries that are not scored, default 1
  rounds: 3                     # scored passes, default 3
  keep_per_query: false         # also store every query's result, default false
  timeout: 30s                  # per query, default 30s

results: file://./results       # file://, s3://, gs://, az://; default file://./results

report:
  out: ./report                 # local folder, default ./report
  title: GloVe-100              # optional caption prefix
  target_recall: 0.95           # for the summary table, default 0.95
  charts: true                  # default true

profiles:                       # optional named overrides, picked with --profile NAME
  quick:
    builds: [float32, scalar-int8]   # subset, by name
    sweep: { hnsw_ef: [32, 128] }    # replaces the matching sweep keys
    measure: { rounds: 1 }           # merges into measure
```

### 2.1 Rules for settings

Settings are the combinations of the `sweep` lists, with these reductions so no setting is
measured that cannot differ from another:

- A build **without quantization** uses only `hnsw_ef`, `exact` and `indexed_only`.
- `oversampling` is used only together with `rescore: true` (it has no effect without it). With
  `rescore: false`, settings that differ only in `oversampling` collapse into one.
- `exact: true` makes `hnsw_ef` irrelevant; those collapse too.
- Each `top_k` value multiplies the settings.

The setting's **label** is its parameters, sorted by name, as `key=value` joined with spaces, for
example `hnsw_ef=64 oversampling=2 rescore=true top_k=10`.

### 2.2 Validation (`jingra check`)

Before any server is contacted, jingra validates the file and reports **every** problem at once,
each with its path (`builds[2].quantization`): missing required keys, wrong types, empty lists,
duplicate build names, a profile naming an unknown build, a `top_k` larger than the truth lists
allow (warning), an unreadable corpus or queries path.

## 3. Inputs

### 3.1 Vectors

- **Parquet:** a list or fixed-size-list column of float32, float16 or float64; ids as integer
  or string columns.
- **NDJSON / JSON Lines:** one object per line with the id and vector fields.
- **Folder:** every `.parquet`, `.ndjson` and `.jsonl` file in it, in name order.
- **URL:** downloaded once into a cache folder (`$JINGRA_CACHE`, default `~/.cache/jingra`),
  checked against the server's `Content-Length`, reused on later runs.

All vectors must have the same dimension; queries must match the corpus dimension. The error
names the file, the row and both numbers. Duplicate corpus ids are an error.

### 3.2 Ids

Qdrant accepts unsigned integers and UUIDs as point ids. jingra keeps the user's ids:

- non-negative integers, and strings that are UUIDs, are used as they are;
- any other id is mapped to a UUID v5 of its text, under a fixed jingra namespace.

The same mapping is applied to the truth lists, so results are compared in one id space. The
original id is also stored in the point's payload as `id`.

### 3.3 Truth

For each query, an ordered list of correct ids, best first. Scoring at `top_k = k` uses the first
k entries. A query with no truth is an error.

## 4. Commands

```
jingra check   <experiment.yaml> [--profile NAME]
jingra ingest  <experiment.yaml> [--profile NAME] [--build NAME]...
jingra measure <experiment.yaml> [--profile NAME] [--build NAME]... [--run ID]
jingra run     <experiment.yaml> [--profile NAME] [--build NAME]... [--run ID]
jingra report  <experiment.yaml> [--profile NAME] [--build NAME]... [--run ID] [--out DIR]
jingra --version
```

Common options: `--log-level error|warn|info|debug|trace` (default `info`), `-v` (= debug),
`--log-filter` (per-module levels, `env_filter` syntax). `RUST_LOG` is honored when no option
is given. The run id defaults to the experiment `name`.

On start, every command except `--version` logs one banner line with the jingra version. The
version is the package version unless `JINGRA_VERSION` is set to a non-blank value.

Exit codes: `0` success, `1` the command failed, `2` the experiment file or the command line is
invalid.

### 4.1 `ingest`

For each selected build, in file order:

1. Open and check the corpus **before** contacting Qdrant, so a wrong path never costs an
   existing collection.
2. If the collection exists: with `replace: true`, delete it; with `replace: false`, stop with an
   error and delete nothing.
3. Create it with the experiment's distance, the corpus dimension, and the build's settings.
4. Upload the corpus in batches of `batch` points with `clients` concurrent requests. Reading
   runs ahead of uploading by at most `queue` batches, so memory stays bounded.
5. Retry a failed batch only for **transient** errors (timeouts, connection errors, HTTP 429 and
   5xx, gRPC `Unavailable`, `DeadlineExceeded`, `ResourceExhausted`), up to `retries` times, with
   exponential backoff and jitter. Any other error (wrong dimension, bad API key, invalid
   request) fails the ingest at once.
6. Wait until Qdrant reports the collection fully indexed (status green and no pending
   optimizations), polling, up to `wait_indexed`. Timing out is an error.
7. Log the number of points, the upload time and the indexing time.

### 4.2 `measure`

For each selected build, the collection must exist and hold as many points as the corpus;
otherwise stop with an error that says to run `ingest`.
If fewer vectors are in an HNSW index than there are points (Qdrant searches segments below
`optimizers_config.indexing_threshold` by brute force), log a warning that says so and how to
index everything, then measure anyway.

For each setting of the build:

1. Run `warmup` passes over all queries, unscored.
2. Run `rounds` passes. Each query is sent once per pass. `workers` queries are in flight at
   once. For every query, record the returned ids in order, the **client time** (from sending
   the request to having the full response) and the **server time** (the time Qdrant reports
   for the request, when it reports one).
3. Measure the wall-clock time of the scored passes as a whole.
4. Score (section 5) and append one record (section 6).

Progress is logged per setting: build, label, recall, QPS, p99.

A query that fails is retried like an ingest batch. A query that still fails stops the command:
a benchmark with silently missing queries is wrong.

### 4.3 `run`

`ingest` then `measure`, one build at a time, so only one build's collection needs to be loaded
at once. After the last build, deletes nothing (collections stay for inspection).

### 4.4 `report`

Reads the records for the run id (and selected builds) from `results`. If a build and label
appear more than once, the newest record is used, and the log says how many were superseded.
Writes into `report.out` (or `--out`):

- `results.csv`: one row per build and setting, columns as in section 6, sorted by build (file
  order) then recall.
- `summary.md`: one row per build: points, best recall, the fastest setting reaching
  `target_recall` (its label, QPS and p99), or "not reached".
- `recall_vs_qps.svg` and `.png`: x recall, y QPS on a log scale, one series per build.
- `recall_vs_p99.svg` and `.png`: x recall, y p99 client latency in ms.
- With `group` labels on builds, the same two charts per group in `<group>/`, each also showing
  the `baseline` group if one exists.

In every chart, each build has one color (16 distinct colors, then repeating colors with a new
marker shape). Each measured point is a faint dot; the build's **Pareto frontier** (points no
other point of the same build beats on both axes) is a bold line through its points. The title
is `report.title` followed by the chart's subject.

With `charts: false`, only the CSV and summary are written.

## 5. Scoring

For one setting, over all scored passes, with k = the setting's `top_k`, `R` the returned ids
(at most k) and `T` the first k truth ids:

| Metric | Definition |
|---|---|
| `recall` | mean over queries of `|R ∩ T| / |T|` |
| `precision` | mean of `|R ∩ T| / |R|` (0 if R is empty) |
| `f1` | mean of the per-query harmonic mean of recall and precision (0 if both are 0) |
| `mrr` | mean of `1 / rank` of the first returned id that is in `T` (0 if none) |
| `qps` | scored queries / wall-clock seconds of the scored passes |
| `qps_latency_model` | `1000 / client_ms_mean`: what one client sending queries back to back would see |
| `client_ms_mean`, `_p50`, `_p90`, `_p95`, `_p99` | over all scored queries; percentiles by linear interpolation between closest ranks |
| `server_ms_*` | the same over server times; empty if Qdrant reported none |

## 6. Records

Each record is one JSON object on one line, appended to a file named
`<run>/<build>/<timestamp>-<random>.jsonl` under `results`. Files are never rewritten, so
concurrent runs and re-runs never lose data.

Fields:

```
run, build, group, label, params (object), top_k, points, queries, rounds, workers,
recall, precision, f1, mrr, qps, qps_latency_model,
client_ms_mean, client_ms_p50, client_ms_p90, client_ms_p95, client_ms_p99,
server_ms_mean, server_ms_p50, server_ms_p90, server_ms_p95, server_ms_p99,
qdrant_version, jingra_version, measured_at (RFC 3339 UTC)
```

With `keep_per_query: true`, a second file next to it with suffix `.queries.jsonl` holds one line
per scored query: `label, pass, query_id, ids, client_ms, server_ms`.

`results.csv` has the same columns except `params` (spread into its label) in this order:
`run, build, group, label, top_k, points, queries, recall, precision, f1, mrr, qps,
qps_latency_model, client_ms_mean, client_ms_p50, client_ms_p90, client_ms_p95, client_ms_p99,
server_ms_mean, server_ms_p50, server_ms_p90, server_ms_p95, server_ms_p99, qdrant_version,
measured_at`.

## 7. Connections

- The URLs come only from the environment variables named in `qdrant.url_env` and
  `qdrant.grpc_url_env`; the API key only from `qdrant.api_key_env`. The key is never logged.
- Collections are created, inspected and deleted over REST, so build options pass to Qdrant as
  JSON, unchanged. Points are uploaded and searched over gRPC.
- `https://` URLs use TLS, verified against the operating system's trust store; `SSL_CERT_FILE`
  adds a CA bundle. Skipping verification is not supported.
- Storage credentials for `s3://`, `gs://` and `az://` come from the standard environment
  variables and credential chains of those services.

## 8. Packaging

- One static binary, `jingra`, built with `cargo build --release`.
- A Docker image (`make docker`), non-root, with the binary as entrypoint.
- `make test` runs unit tests and integration tests against a pinned Qdrant container.
- Minimum supported Qdrant: 1.18. TurboQuant and the `turbo*` datatypes need 1.20.

## 9. Not in scope

- Engines other than Qdrant.
- Filtered, sparse, hybrid or multi-vector search.
- Computing truth (exact neighbors) inside jingra; benchmark scripts do that, and
  `sweep.exact: [true]` checks it.
