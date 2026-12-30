"""Asks Qdrant how much memory each collection uses, while they are still loaded, and checks that
the HNSW searches used the index. A full scan would look like perfect agreement."""
import re

from bm25 import COLLECTION, call
from common import KEYWORDS, OUT, write_json


def collection(model):
    """The name jingra gives a model's collection: lower case, other characters as dashes."""
    return "jingra-embedding-relevance-" + re.sub(r"[^a-z0-9_-]", "-", model.lower())


def searches(telemetry):
    """Per collection: how many searches of each kind Qdrant ran, summed over its segments."""
    found = {}
    for c in telemetry["collections"]["collections"]:
        kinds = found.setdefault(c["id"], {})
        for shard in c["shards"]:
            for segment in (shard.get("local") or {}).get("segments", []):
                for index in segment["vector_index_searches"]:
                    for kind, v in index.items():
                        if isinstance(v, dict) and v.get("count"):
                            kinds[kind] = kinds.get(kind, 0) + v["count"]
    return found


if __name__ == "__main__":
    names = (OUT / "jingra" / "models.txt").read_text().split()
    wanted = {KEYWORDS: COLLECTION} | {n: collection(n) for n in names}
    kinds = searches(call("GET", "/telemetry?details_level=6"))
    found = {}
    for name, stored in wanted.items():
        info = call("GET", f"/collections/{stored}")
        found[name] = {
            "memory": call("GET", f"/collections/{stored}/memory"),
            "points": info["points_count"],
            "indexed_vectors": info.get("indexed_vectors_count"),
            "segments": info.get("segments_count"),
            "searches": kinds.get(stored, {}),
        }
        if name != KEYWORDS and not found[name]["searches"].get("unfiltered_hnsw"):
            raise SystemExit(f"error: {name}: no search used the HNSW index: {found[name]['searches']}")
    write_json(OUT / "memory.json", found)
    print(f"memory: {len(found)} collections, all with HNSW searches")
