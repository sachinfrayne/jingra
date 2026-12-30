"""Writes the files jingra reads, for every model that has vectors.

OUT/jingra/<model>/docs.parquet       article id and vector
OUT/jingra/<model>/questions.parquet  question id, vector, `right` (expert labels), `nearest`
                                      (each question's exact 10 nearest articles, by brute force)
OUT/jingra/<model>/relevance.yaml     exact search, scored against the expert labels
OUT/jingra/<model>/agreement.yaml     HNSW and exact search, scored against `nearest`
OUT/jingra/all.yaml                   every model, for `jingra report`
OUT/jingra/models.txt                 the model names, for bench.sh
"""
import json

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
import yaml

from common import OUT, TOP_K, embedded, questions

# Qdrant's default graph, and hnsw_ef at its default (the same as ef_construct). The two thresholds
# are the only changes. By default, Qdrant neither builds an index (indexing_threshold) nor uses
# one (full_scan_threshold) below about 10 MB of vectors, and an "HNSW" search would silently be a
# full scan with perfect agreement. memory.py checks that the index was used.
HNSW = {"m": 16, "ef_construct": 100}
USE_INDEX = {"optimizers_config": {"indexing_threshold": 1}, "hnsw_config": {"full_scan_threshold": 10}}


def nearest(docs, asked, k=TOP_K):
    """Row numbers of the k articles closest to each question (unit vectors), best first."""
    scores = asked.astype(np.float64) @ docs.astype(np.float64).T
    return np.argsort(-scores, axis=1, kind="stable")[:, :k]


def experiment(names, folder, truth, sweep, version):
    return {
        "name": "embedding-relevance",
        "qdrant": {"collection_prefix": "jingra", "version": version},
        "distance": "cosine",
        "top_k": TOP_K,
        "corpus": {"path": f"{folder}docs.parquet", "id": "id", "vector": "vector"},
        "queries": {"path": f"{folder}questions.parquet", "id": "id", "vector": "vector", "truth": truth},
        "hnsw": HNSW,
        "builds": [{"name": n, "collection": USE_INDEX} for n in names],
        "sweep": sweep,
        "measure": {"keep_per_query": True},
    }


def table(vectors, **columns):
    flat = pa.array(vectors.reshape(-1), type=pa.float32())
    lists = pa.FixedSizeListArray.from_arrays(flat, vectors.shape[1])
    return pa.table({"id": pa.array(range(len(vectors)), type=pa.int64()), "vector": lists, **columns})


def main(version):
    root = OUT / "jingra"
    right = [q["right"] for q in questions()]
    done = []
    for name, vectors in embedded():
        done.append(name)
        docs, asked = np.load(vectors / "docs.npy"), np.load(vectors / "questions.npy")
        folder = root / name
        folder.mkdir(parents=True, exist_ok=True)
        pq.write_table(table(docs), folder / "docs.parquet")
        labels = {
            "right": pa.array(right, type=pa.list_(pa.int64())),
            "nearest": pa.array(nearest(docs, asked).tolist(), type=pa.list_(pa.int64())),
        }
        pq.write_table(table(asked, **labels), folder / "questions.parquet")
        both = {"exact": [True, False], "hnsw_ef": [HNSW["ef_construct"]]}
        for run, truth, sweep in [("relevance", "right", {"exact": [True]}), ("agreement", "nearest", both)]:
            e = experiment([name], "", truth, sweep, version)
            e["results"] = "file://../results"
            (folder / f"{run}.yaml").write_text(yaml.safe_dump(e, sort_keys=False))
    if not done:
        raise SystemExit("error: no vectors yet, run embed.py first")
    e = experiment(done, f"{done[0]}/", "right", {"exact": [True]}, version)
    e["report"] = {"title": "WixQA, 6,221 articles"}
    (root / "all.yaml").write_text(yaml.safe_dump(e, sort_keys=False))
    (root / "models.txt").write_text("\n".join(done) + "\n")
    print(json.dumps({"models": done}))


if __name__ == "__main__":
    import os

    main(os.environ["QDRANT_VERSION"])
