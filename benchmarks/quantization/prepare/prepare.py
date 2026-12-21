"""Prepare step: read your folders, settle the golden answers, write jingra's inputs.

Runs in the prepare container with the experiment folder at /experiment and the work folder
at /work. Writes work/prepared/ (vectors, queries with their correct answers) and the files in
jingra_files.py. Errors in your files or config are printed as one clear line, without a
traceback, and exit with status 2.
"""

import os
import sys
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

from common import ConfigError, load_config
from golden import GoldenError, resolve_golden
from jingra_files import count_settings, write_all
from read_vectors import VectorInputError, check_folder_contents, read_folder


def _write(path, columns):
    pq.write_table(pa.table(columns), path)


def prepare(experiment_dir, work_dir, profile=None):
    full = load_config(experiment_dir / "experiment.yaml")
    cfg = load_config(experiment_dir / "experiment.yaml", profile=profile) if profile else full
    print(f"Experiment: {len(cfg['builds'])} build(s), distance {cfg['distance']}, recall@{cfg['top_k']}"
          + (f" (profile {profile})" if profile else ""))

    c, q = cfg["corpus"], cfg["queries"]
    check_folder_contents(experiment_dir / c["path"], c["path"])
    check_folder_contents(experiment_dir / q["path"], q["path"])
    data_ids, data = read_folder(experiment_dir / c["path"], c["id"], c["vector"], "corpus")
    query_ids, queries = read_folder(experiment_dir / q["path"], q["id"], q["vector"], "queries")
    if data.shape[1] != queries.shape[1]:
        raise VectorInputError(
            f"data vectors have {data.shape[1]} dimensions but query vectors have {queries.shape[1]}"
        )
    print(f"Read {len(data_ids):,} data vectors and {len(query_ids):,} queries of {data.shape[1]} dimensions.")
    m = cfg["measure"]
    print(
        f"This run measures {count_settings(cfg):,} settings ({len(cfg['builds'])} builds), "
        f"{m.get('warmup', 1)} warmup and {m.get('rounds', 3)} measured pass(es) each. "
        "Larger inputs take longer; README.md explains how."
    )

    golden = resolve_golden(
        experiment_dir / cfg["golden"]["path"], data_ids, data, query_ids, queries, cfg["distance"], cfg["top_k"]
    )

    # Point ids are row numbers. Non-negative integers go to Qdrant unchanged (SPEC 3.2), so the
    # truth lists below match the returned ids exactly, whatever your own ids look like.
    # id_map.parquet maps them back to your ids.
    row = {original: i for i, original in enumerate(data_ids)}
    prepared = work_dir / "prepared"
    prepared.mkdir(parents=True, exist_ok=True)
    vector_type = pa.list_(pa.float32())
    _write(
        prepared / "data.parquet",
        {"id": pa.array(np.arange(len(data_ids), dtype=np.int64)), "vector": pa.array(list(data), type=vector_type)},
    )
    _write(
        prepared / "queries.parquet",
        {
            "id": pa.array(query_ids, type=pa.string()),
            "vector": pa.array(list(queries), type=vector_type),
            "truth": pa.array([[row[n] for n in ns] for ns in golden.neighbors], type=pa.list_(pa.int64())),
        },
    )
    _write(
        prepared / "id_map.parquet",
        {"id": pa.array(np.arange(len(data_ids), dtype=np.int64)), "original_id": pa.array(data_ids, type=pa.string())},
    )

    counts = {"data": len(data_ids), "queries": len(query_ids)}
    command = write_all(cfg, int(data.shape[1]), work_dir, counts, golden.source, profile=profile, full_cfg=full)
    check = "reported as a ceiling" if golden.source == "user" else "must reproduce them"
    print(f"Golden answers: {golden.source}. Exact search ({command}) {check}.")
    print(f"Wrote {work_dir / 'experiment.yaml'} and {work_dir / 'sanity.yaml'}.")


def main():
    experiment_dir = Path(os.environ.get("EXPERIMENT_DIR", "/experiment"))
    work_dir = Path(os.environ.get("WORK_DIR", "/work"))
    profile = os.environ.get("PROFILE", "").strip() or None
    try:
        prepare(experiment_dir, work_dir, profile)
    except (ConfigError, VectorInputError, GoldenError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
