"""Maintainer script: builds the example data, queries and golden answers shipped in the repo.

Not part of a normal run. It documents exactly where the example comes from:

  Dataset: Qdrant/dbpedia-entities-openai3-text-embedding-3-large-1536-1M on Hugging Face
           (MIT license). OpenAI text-embedding-3-large embeddings of DBpedia entities,
           1536 dimensions.
  Sample:  5,000 documents and 200 queries drawn at random (seed 0) from the first parquet
           shard, with no overlap. Only the entity id and the vector are kept, no text.
           Vectors are stored as float16 to keep the repository small.

Usage (needs numpy, pyarrow, pyyaml; downloads about 370 MB once):
  python prepare/make_example.py [path/to/0.parquet]
"""

import sys
import urllib.request
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

sys.path.insert(0, str(Path(__file__).resolve().parent))
from golden import resolve_golden  # noqa: E402
from read_vectors import read_folder  # noqa: E402

SHARD_URL = (
    "https://huggingface.co/api/datasets/Qdrant/dbpedia-entities-openai3-text-embedding-3-large-1536-1M"
    "/parquet/default/train/0.parquet"
)
VECTOR_COLUMN = "text-embedding-3-large-1536-embedding"
DOCS, QUERIES, SEED, TOP_K = 5_000, 200, 0, 10


def main(shard=None):
    here = Path(__file__).resolve().parents[1]
    if shard is None:
        shard = Path("/tmp/dbpedia-openai3-large-1536-shard0.parquet")
        if not shard.exists():
            print(f"Downloading {SHARD_URL} ...")
            urllib.request.urlretrieve(SHARD_URL, shard)
    table = pq.read_table(shard, columns=["_id", VECTOR_COLUMN])
    rng = np.random.default_rng(SEED)
    picked = rng.choice(table.num_rows, size=DOCS + QUERIES, replace=False)

    def write(rows, path):
        sub = table.take(pa.array(np.sort(rows)))
        vectors = np.asarray(sub.column(VECTOR_COLUMN).to_pylist(), dtype=np.float16)
        out = pa.table({"id": sub.column("_id"), "vector": pa.array(list(vectors), type=pa.list_(pa.float16()))})
        path.parent.mkdir(parents=True, exist_ok=True)
        pq.write_table(out, path, compression="zstd")
        print(f"Wrote {path} ({out.num_rows} rows, {path.stat().st_size / 1e6:.1f} MB)")

    write(picked[:DOCS], here / "data" / "example.parquet")
    write(picked[DOCS:], here / "queries" / "example.parquet")

    data_ids, data = read_folder(here / "data", "id", "vector", "data")
    query_ids, queries = read_folder(here / "queries", "id", "vector", "queries")
    golden = resolve_golden(here / "golden", data_ids, data, query_ids, queries, "cosine", TOP_K)
    print(f"Golden answers: {golden.source}")


if __name__ == "__main__":
    main(*(Path(a) for a in sys.argv[1:]))
