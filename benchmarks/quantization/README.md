# Quantization benchmark on your own vectors: which compression fits?

Compare full-precision search with every Qdrant quantization method and compressed storage
type, on **your own vectors and queries**, and get Pareto charts of recall against speed. It
runs locally in Docker; the only thing you need is Docker.

Unlike the fixed [GloVe benchmark](../glove-100-hnsw/), this one is meant to be run on your own
data. The folders ship with a small example. Replace it with your data, as described below. It is
a tuning aid for Qdrant, not a comparison with other databases.

## Before you start

- **Delete the example files** `data/example.parquet` and `queries/example.parquet` before you
  add your own. The run reads every vector file in a folder, so the example rows would be mixed
  into your data. The run refuses to start if the example sits next to your files.
- **Delete `golden/golden.jsonl` and `golden/fingerprint.json`** before you add your own
  relevance labels. Those two files are the benchmark's own answers for the example.
- **Check the dimensions.** Query vectors must have the same number of dimensions as the data
  vectors. The run stops with both numbers if they differ.

## Run it in three steps

1. **Put your files in the folders.** Delete the example files (see above), then copy your
   vectors into [`data/`](data/) and your query vectors into [`queries/`](queries/). Parquet,
   JSON Lines and NumPy `.npy` all work, with any id format. To keep your files outside the
   clone, see [Your files outside the clone](#your-files-outside-the-clone) below. To try the
   example first, skip this step.
2. **Check [`experiment.yaml`](experiment.yaml).** Set `distance` to what your embedding model
   uses, and the field names under `corpus:` and `queries:` if yours are not `id` and
   `vector`. Everything else has sensible defaults; every setting is explained in the file.
   The file is a [jingra experiment file](../../SPEC.md) with a few additions (see
   [How a run works](#how-a-run-works)).
3. **Run it** from the repository root, with Docker running:

   ```bash
   git clone https://github.com/sachinfrayne/jingra && cd jingra
   benchmarks/quantization/run.sh quick    # a few builds, a few minutes: checks everything works
   benchmarks/quantization/run.sh          # every build and setting in experiment.yaml
   ```

   The first run also builds two images (jingra, compiled from source, and a small Python
   image), which adds a few minutes. Later runs reuse them. With Podman, run
   `CONTAINER=podman benchmarks/quantization/run.sh quick`.

   `quick` is the `quick` entry under `profiles:` in `experiment.yaml`. Any other profile you
   add there runs the same way: `run.sh NAME`.

Before the sweep starts, the run prints how many settings it will measure, so you can see the
size of the job before it begins.

### Your files outside the clone

Set one or more of these before `run.sh`. Each points at a folder you already have. The run
reads your files from there and writes everything it produces into `work/`:

```bash
DATA_DIR=/path/to/vectors QUERIES_DIR=/path/to/queries GOLDEN_DIR=/path/to/labels \
  benchmarks/quantization/run.sh quick
```

`GOLDEN_DIR` must be writable, because computed answers are saved there. The same delete rules
apply to that folder.

### How long it takes

Three things grow with your data:

- **Golden answers** (computed only if you have no labels): brute force compares every query
  with every vector, so the time grows with vectors times queries.
- **Loading** runs once per build (16 in the example), and each time it writes every vector,
  so it grows with the number of vectors, times the number of builds.
- **Benchmark** runs every measured setting, with each query repeated for each measured pass,
  so it grows with queries times settings times passes.

For scale, the shipped example (5,000 vectors, 200 queries, 245 settings, 16 builds) took about
1.5 minutes for the full run with jingra 1.0, after the images were built, on one laptop. Measure the
quick run first, then multiply: a dataset with ten times the vectors takes roughly ten times as
long to load. Expect more, not less, on your own machine when other work is running. A dataset
much larger than the example is better run on a machine close to the Qdrant cluster; see the
caveats below.

When the run finishes, it prints the summary table in the terminal. Everything is saved in
`benchmarks/quantization/work/report/`. Start with the interactive report, which opens in any
browser (on Linux, use `xdg-open` instead of `open`):

```bash
open benchmarks/quantization/work/report/report.html
```

In it you can switch builds or whole families on and off, switch between throughput and
latency, zoom into the high-recall end, and hover a point to see the exact settings behind it.
It is a single file that works offline, so you can also send it to someone. The same results
are saved as `summary.md`, and jingra's own CSV and charts are in `jingra/`:

```bash
open benchmarks/quantization/work/report/summary.md
open benchmarks/quantization/work/report/jingra   # jingra's CSV, summary and charts
```

Each run replaces the previous `work/report/` and `work/results/`, so copy them somewhere first
if you want to keep them.

You don't need correct answers to start. The run finds the exact top results for every query
by brute force and saves them in [`golden/`](golden/). If you have your own correct answers,
such as human relevance labels, delete the two benchmark files in `golden/` and put your labels
there instead (see `golden/README.md`).

## What you get

Everything is in `work/report/`:

- **`report.html`**: the interactive report. Filter builds and families, switch metrics, zoom,
  and hover points for their settings. Open it in a browser; it needs no internet connection.
- **`summary.md`**: one row per build with its estimated memory, the best recall it reached,
  and the fastest setting that meets the target recall (`report.target_recall`, 0.95 by
  default). This is the benchmark's own summary.
- **`jingra/`**: what `jingra report` writes.
  - `results.csv`: every measured point, one row per build and setting, for your own analysis.
  - `summary.md`: jingra's shorter summary (no memory estimates). It sits in `jingra/` so it
    never overwrites the benchmark's `summary.md`.
  - `recall_vs_qps.svg` and `recall_vs_p99.svg` (and `.png`): every build on one chart.
  - One folder per family (`turbo/`, `binary/`, `scalar/`, `product/`, `datatype/`): the same
    charts for just that family, always with the float32 baseline (the `baseline` group).
- **`sanity/results.csv`**: the exact-search check (see below).

The raw records are in `work/results/`, one JSON line per build and setting.

### How to read the charts

Each line is one build. Each dot is one combination of query settings (`hnsw_ef`, and for
quantized builds `oversampling` and `rescore`), with every query run several times.

- **Across:** recall, the share of the correct top-k results that came back.
- **Up:** queries per second (throughput chart, logarithmic axis) or p99 latency in
  milliseconds (latency chart, where lower is better).
- **The bold line:** the build's best trade-offs. No other dot of the same build is both
  more accurate and faster.
- **Faint dots:** settings another setting of the same build beats on both counts. They are
  usually noise.

Up and to the right is better on the throughput chart. A build whose line sits close to the
float32 line uses less memory for nearly the same result.

### The built-in check

After the sweep and before the report, the run does an exact (brute-force) search on the plain
float32 build and confirms it reproduces the golden answers (recall of at least 0.999). If it
doesn't (for example the golden answers were computed with a different distance) the run stops
without a report, because every number would be measured against wrong answers.

With your own golden answers (human labels, for example), exact search is not expected to
reproduce them, so the run does not stop. It reports the recall exact search reaches against
your labels instead: that is the best any build can do, and `summary.md` says so.

### How a run works

1. **Prepare** (Python container). Reads `experiment.yaml` and your folders, settles the golden
   answers, and writes into `work/`:
   - `prepared/data.parquet` and `prepared/queries.parquet`: your vectors as float32, with the
     correct answers in the queries file's `truth` column. Point ids are row numbers, so any id
     format works; `prepared/id_map.parquet` maps them back to your ids.
   - `experiment.yaml`: the jingra experiment file. It holds every build and your profiles, so
     `--profile` works on it as it does on any jingra file. Do not edit it; it is rewritten on
     every run.
   - `sanity.yaml`: the exact-search check. Its build has the same name as your plain float32
     build, so it measures the collection the sweep already loaded (`jingra-<name>-float32`)
     without loading it again. If the selected builds have no plain float32 build, it loads its
     own (`float32-exact`).
   - `bench.env` and `benchmark.json`: small files for the next two steps.
2. **Benchmark** (jingra container). Waits for Qdrant, then runs
   `jingra run work/experiment.yaml [--profile NAME]`, `jingra measure work/sanity.yaml`, the
   check, and `jingra report work/experiment.yaml`. See [`bench.sh`](bench.sh).
3. **Summary** (Python container). Reads `work/report/jingra/results.csv` and writes
   `summary.md` and `report.html`.

`experiment.yaml` differs from a plain jingra file in these ways: `corpus.path` and
`queries.path` name folders that may also hold `.npy` files, `queries` has no `truth` (the
answers come from `golden.path`), `top_k` is one number, and `results` and `report.out` are set
by the benchmark. Every other key is passed to jingra unchanged.

## What is compared

| Build                                            | What it is                                                      | Vector memory vs float32 |
| ------------------------------------------------ | --------------------------------------------------------------- | ------------------------ |
| `float32`                                      | Full precision, no compression. The baseline.                   | 1x                       |
| `scalar-int8`                                  | Scalar quantization, 8 bits per dimension.                      | 1/4 (quantized copy)     |
| `turbo-8bit` ... `turbo-1bit`                | TurboQuant at 8, 4, 2, 1.5 and 1 bits per dimension.            | 1/4 to 1/32              |
| `binary-1bit`, `-1.5bit`, `-2bit`          | Binary quantization at 1, 1.5 and 2 bits per dimension.         | 1/32 to 1/16             |
| `binary-1bit-asym`                             | 1-bit binary vectors scored against 8-bit queries (asymmetric). | 1/32                     |
| `product-x16`                                  | Product quantization, 16x compression.                          | 1/16                     |
| `float16-storage`, `turbo16-storage`, `turbo8-storage`, `turbo4-storage` | Smaller storage types (`float16`, `turbo16`, `turbo8`, `turbo4`) for the vectors themselves. | 1/2 to 1/8 |

With quantization, Qdrant keeps the original vectors as well and only the quantized copy has
to stay in RAM; storage types replace the original vectors. Memory figures in `summary.md` are
estimates from bits per dimension, not measurements.

To add or change a build, edit its line in `experiment.yaml`. The `quantization` and
`datatype` values go to Qdrant unchanged, so any option from the
[Qdrant quantization docs](https://qdrant.tech/documentation/manage-data/quantization/) works.
A build can also set `hnsw`, `on_disk` and `collection` (any other Qdrant collection option),
as in any jingra file. TurboQuant 8-bit and the `turbo8`/`turbo16` types need Qdrant 1.20 or
newer, which is what `qdrant.version` pins.

## Caveats

- **Your machine, not a server.** Qdrant and the benchmark client share Docker's CPUs, so
  absolute speeds will differ in production. Compare builds with each other, not with a
  number from somewhere else.
- **One run.** Repeated runs move individual points by roughly 10 to 15% (measured on the
  GloVe benchmark in this repository), so treat close results as equal.
- **Recall is only as good as the golden answers.** With computed answers, recall means "how
  close to exact search". With your own labels, it means "how close to your labels".
- **Every collection stays loaded.** jingra loads one build at a time but does not delete
  the collections afterwards, so by the end Qdrant holds one collection per build. With large
  data, give the container runtime enough memory for all of them, or run fewer builds at once
  with a profile.
- **Dataset size matters.** Small datasets are nearly exact even with aggressive settings.
  Test with a realistic number of vectors, ideally the size you will run in production or a
  large sample of it.

## Example

The shipped example is 5,000 DBpedia entities and 200 held-out queries, embedded with OpenAI
`text-embedding-3-large` at 1536 dimensions, taken from the MIT-licensed
[`Qdrant/dbpedia-entities-openai3-text-embedding-3-large-1536-1M`](https://huggingface.co/datasets/Qdrant/dbpedia-entities-openai3-text-embedding-3-large-1536-1M)
dataset (vectors and entity ids only, stored as float16).
[`prepare/make_example.py`](prepare/make_example.py) rebuilds it.

### Example results

From one full run of the shipped example with jingra 1.0 and Qdrant 1.20.3 (summary and
interactive report on [jingra.com](https://jingra.com)). The numbers describe Qdrant, not the
tool, but rerun it before you quote them. What this example showed:

- **At 1 bit per dimension (32x smaller), TurboQuant kept much more recall than binary
  quantization:** best recall 0.996 against 0.964. Scoring 8-bit queries against the 1-bit
  binary vectors (`binary-1bit-asym`) closed most of that gap, at 0.995.
- **At 2 bits per dimension, both did well:** TurboQuant reached 1.000 and binary 0.9845.
- **Compressed storage types:** `turbo16-storage` stayed close to float32 (0.9995) at half the
  size, `float16-storage` and `turbo8-storage` reached 0.9985 and 0.998, and `turbo4-storage`
  topped out at 0.963.
- **Product quantization reached full recall but was the slowest:** 5,233 queries per second
  at recall 0.95, against 8,313 for float32 and 12,500 to 14,900 for the scalar, TurboQuant
  and binary builds that reached 0.95.

What it does not show: this example has only 5,000 vectors, so search is nearly exact and fast
for every build, and speed differences of 10 to 15% are within run-to-run noise. It shows
how the experiment works. Your own, larger data is what tells you which build to use.

## Troubleshooting

- *"contains example.parquet next to your own files".* Delete `example.parquet` from that folder
  (see Before you start). Your rows would otherwise be mixed with the example's.
- *"golden/ holds both your labels and the benchmark's own answers", or "golden/golden.jsonl is
  the name the benchmark writes its own answers to".* Delete the two benchmark files named in the
  message, or rename your labels file, then run again.
- *"No vector files", "dimension" or "duplicate id" errors.* The message names the file and
  the problem; fix the file and run again.
- *The sanity check fails.* The answers in `golden/` don't match the data. Delete
  `golden/golden.jsonl` and `golden/fingerprint.json` to have them recomputed, or check the
  `distance` setting.
- *Unknown key errors.* `experiment.yaml` accepts only the keys it documents, so a typo never
  falls back to a default. The message names the key. An error from jingra about
  `work/experiment.yaml` names the key the same way; fix it in `experiment.yaml`, not in `work/`.
- *Qdrant is killed or ingest fails part-way.* Docker's VM is out of memory; give it more (see
  "Every collection stays loaded" above).
- *A data-preparation crash, or "no such image" on an Apple Silicon Mac with Podman.* The
  Python image was pulled for x86 and runs under emulation. Run with
  `DOCKER_DEFAULT_PLATFORM=linux/arm64`, after `docker pull --platform linux/arm64 python:3.12-slim`.
- *Only the standalone `docker-compose` binary.* Run with `COMPOSE=docker-compose`. With
  Podman, run with `CONTAINER=podman` (or `COMPOSE="podman compose"`).
- *Run the prepare step's unit tests:* `benchmarks/quantization/run.sh test`.
