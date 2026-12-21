import json

import numpy as np
import pyarrow.parquet as pq
import yaml

from prepare import prepare

EXPERIMENT = """
name: tiny
qdrant: { version: 1.20.3 }
distance: dot
top_k: 3
builds:
  - { name: float32, group: baseline }
  - { name: scalar-int8, group: scalar, quantization: { scalar: { type: int8 } } }
sweep: { hnsw_ef: [16, 32], oversampling: [2.0], rescore: [true] }
profiles:
  quick: { builds: [scalar-int8], measure: { rounds: 1 } }
"""


def make_experiment(tmp_path, golden_rows=None):
    exp = tmp_path / "exp"
    for d in ("data", "queries", "golden"):
        (exp / d).mkdir(parents=True)
    (exp / "experiment.yaml").write_text(EXPERIMENT)
    rng = np.random.default_rng(3)
    np.save(exp / "data" / "vectors.npy", rng.normal(size=(20, 4)).astype(np.float32))
    with open(exp / "queries" / "q.jsonl", "w") as f:
        for i, v in enumerate(rng.normal(size=(3, 4))):
            f.write(json.dumps({"id": f"query {i}", "vector": v.tolist()}) + "\n")
    if golden_rows:
        with open(exp / "golden" / "labels.jsonl", "w") as f:
            for qid, ns in golden_rows:
                f.write(json.dumps({"query_id": qid, "neighbors": ns}) + "\n")
    return exp


def test_prepare_writes_parquet_with_row_ids_and_truth_matching_golden(tmp_path):
    exp = make_experiment(tmp_path)
    work = tmp_path / "work"
    prepare(exp, work)

    data = pq.read_table(work / "prepared/data.parquet").to_pydict()
    assert data["id"] == list(range(20))
    queries = pq.read_table(work / "prepared/queries.parquet").to_pydict()
    assert queries["id"] == ["query 0", "query 1", "query 2"]

    # The truth lists are row numbers of the golden answers' own ids.
    id_map = dict(zip(*pq.read_table(work / "prepared/id_map.parquet").to_pydict().values()))
    golden = [json.loads(l) for l in (exp / "golden/golden.jsonl").read_text().splitlines()]
    assert [[id_map[i] for i in t] for t in queries["truth"]] == [g["neighbors"] for g in golden]
    assert all(len(t) == 3 for t in queries["truth"])

    doc = yaml.safe_load((work / "experiment.yaml").read_text())
    assert doc["name"] == "tiny" and doc["top_k"] == 3 and doc["distance"] == "dot"
    assert (work / "prepared" / "data.parquet").exists() and doc["corpus"]["path"] == "prepared/data.parquet"
    assert "SANITY_MODE=check" in (work / "bench.env").read_text()
    meta = json.loads((work / "benchmark.json").read_text())
    assert meta["counts"] == {"data": 20, "queries": 3, "golden_source": "computed"}


def test_prepare_with_a_profile_and_user_labels(tmp_path):
    exp = make_experiment(tmp_path, [(f"query {i}", ["vectors.npy:1", "vectors.npy:7"]) for i in range(3)])
    work = tmp_path / "work"
    prepare(exp, work, profile="quick")

    queries = pq.read_table(work / "prepared/queries.parquet").to_pydict()
    assert queries["truth"] == [[1, 7]] * 3
    env = (work / "bench.env").read_text()
    assert "PROFILE=quick" in env and "SANITY_MODE=ceiling" in env and "SANITY_COMMAND=run" in env
    assert [b["name"] for b in json.loads((work / "benchmark.json").read_text())["builds"]] == ["scalar-int8"]
