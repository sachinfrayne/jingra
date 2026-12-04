"""Prepare step: read the user's folders, settle the golden answers, write jingra's inputs.

Runs in the prepare container with the experiment folder at /experiment and the work folder
at /work. Errors in the user's files or config are printed as one clear line, without a
traceback, and exit with status 2.
"""

import json
import os
import sys
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

from common import ConfigError, load_config
from generate_configs import count_settings, write_all
from golden import GoldenError, resolve_golden
from read_vectors import VectorInputError, check_folder_contents, read_folder


def _write_vectors(path, columns):
    pq.write_table(pa.table(columns), path)


def prepare(experiment_dir, work_dir, quick):
    cfg = load_config(experiment_dir / "experiment.yaml", quick=quick)
    print(f"Experiment: {len(cfg['variants'])} variant(s), distance {cfg['distance']}, recall@{cfg['top_k']}"
          + (" (quick preset)" if quick else ""))

    d, q = cfg["data"], cfg["queries"]
    check_folder_contents(experiment_dir / d["folder"], d["folder"])
    check_folder_contents(experiment_dir / q["folder"], q["folder"])
    data_ids, data = read_folder(experiment_dir / d["folder"], d["id_field"], d["vector_field"], "data")
    query_ids, queries = read_folder(experiment_dir / q["folder"], q["id_field"], q["vector_field"], "queries")
    if data.shape[1] != queries.shape[1]:
        raise VectorInputError(
            f"data vectors have {data.shape[1]} dimensions but query vectors have {queries.shape[1]}"
        )
    print(f"Read {len(data_ids):,} data vectors and {len(query_ids):,} queries of {data.shape[1]} dimensions.")
    settings = count_settings(cfg)
    print(
        f"This run measures {settings:,} settings ({len(cfg['variants'])} variants), "
        f"{cfg['rounds']['warmup']} warmup and {cfg['rounds']['measured']} measured pass(es) each. "
        "Larger inputs take longer; README.md explains how."
    )

    golden = resolve_golden(
        experiment_dir / cfg["golden"]["folder"], data_ids, data, query_ids, queries, cfg["distance"], cfg["top_k"]
    )

    # Qdrant point ids must be numbers or UUIDs, and jingra compares returned ids with the golden
    # ids as text. Using row numbers internally (with a map back) works for any user id.
    internal = {original: i for i, original in enumerate(data_ids)}
    prepared = work_dir / "prepared"
    prepared.mkdir(parents=True, exist_ok=True)
    vector_type = pa.list_(pa.float32())
    _write_vectors(
        prepared / "data.parquet",
        {"id": pa.array(np.arange(len(data_ids), dtype=np.int64)), "vector": pa.array(list(data), type=vector_type)},
    )
    _write_vectors(
        prepared / "queries.parquet",
        {
            "id": pa.array(query_ids),
            "vector": pa.array(list(queries), type=vector_type),
            "ground_truth": pa.array([[str(internal[n]) for n in ns] for ns in golden.neighbors]),
        },
    )
    _write_vectors(prepared / "id_map.parquet", {"internal_id": pa.array(range(len(data_ids))), "id": pa.array(data_ids)})
    (prepared / "counts.json").write_text(
        json.dumps({"data": len(data_ids), "queries": len(query_ids), "golden_source": golden.source})
    )

    steps = write_all(cfg, data.shape[1], work_dir, golden_source=golden.source)
    print(f"Golden answers: {golden.source}. Wrote {len(steps)} steps for the benchmark.")


def main():
    experiment_dir = Path(os.environ.get("EXPERIMENT_DIR", "/experiment"))
    work_dir = Path(os.environ.get("WORK_DIR", "/work"))
    quick = os.environ.get("QUICK", "") == "1"
    try:
        prepare(experiment_dir, work_dir, quick)
    except (ConfigError, VectorInputError, GoldenError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
