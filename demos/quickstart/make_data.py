#!/usr/bin/env python3
"""Writes a small synthetic dataset for the jingra quickstart demo.

Vectors are drawn around a few random centers, so the data has some structure (like real
embeddings) and approximate search has something to get wrong. The correct answers come from
exact cosine search with numpy.

    python3 make_data.py [--points 20000] [--queries 200] [--dim 128] [--top 100] [--out data]
"""
import argparse
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq


def normalize(x):
    return x / np.linalg.norm(x, axis=1, keepdims=True)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--points", type=int, default=20000)
    p.add_argument("--queries", type=int, default=200)
    p.add_argument("--dim", type=int, default=128)
    p.add_argument("--top", type=int, default=100, help="correct answers kept per query")
    p.add_argument("--centers", type=int, default=50)
    p.add_argument("--seed", type=int, default=7)
    p.add_argument("--out", default="data")
    a = p.parse_args()

    rng = np.random.default_rng(a.seed)
    centers = rng.normal(size=(a.centers, a.dim)).astype(np.float32)

    def sample(n):
        picks = rng.integers(0, a.centers, size=n)
        return normalize(centers[picks] + 0.6 * rng.normal(size=(n, a.dim)).astype(np.float32))

    points = sample(a.points)
    queries = sample(a.queries)

    # Exact top results by cosine similarity (vectors are unit length, so a dot product).
    scores = queries @ points.T
    top = np.argsort(-scores, axis=1)[:, : a.top]

    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    vec_type = pa.list_(pa.float32(), a.dim)
    pq.write_table(
        pa.table({"id": pa.array(np.arange(a.points, dtype=np.int64)), "vector": pa.array(list(points), type=vec_type)}),
        out / "points.parquet",
    )
    pq.write_table(
        pa.table(
            {
                "id": pa.array(np.arange(a.queries, dtype=np.int64)),
                "vector": pa.array(list(queries), type=vec_type),
                "neighbors": pa.array([row.tolist() for row in top], type=pa.list_(pa.int64())),
            }
        ),
        out / "queries.parquet",
    )
    print(f"wrote {a.points} points and {a.queries} queries ({a.dim} dimensions) to {out}/")


if __name__ == "__main__":
    main()
