"""The keyword baseline: BM25 in Qdrant, on sparse vectors that Qdrant makes from the text.

jingra has no sparse search (SPEC.md section 9), so this talks to Qdrant itself. It writes
OUT/bm25/results.jsonl in the shape of jingra's per-query files, and OUT/bm25/meta.json.
"""
import json
import os
import time
import urllib.error
import urllib.request

import numpy as np

from common import KEYWORDS, OUT, TOP_K, articles, questions, write_json, write_jsonl

URL = os.environ.get("QDRANT_URL", "http://localhost:6333")
COLLECTION = "jingra-embedding-relevance-bm25"
K, B, FIRST_AVG_LEN = 1.2, 0.75, 256.0


def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(URL + path, data, {"Content-Type": "application/json"}, method=method)
    try:
        with urllib.request.urlopen(req, timeout=300) as r:
            return json.load(r)["result"]
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"{method} {path}: {e.code} {e.read()[:500]!r}") from None


def length_from(values, avg_len, k=K, b=B):
    """An article's length in BM25 words, worked back from its stored weights.

    Each weight is v = f(k+1) / (f + k(1-b+bL/avg)), and the counts f add up to L.
    """
    v = np.asarray(values, dtype=np.float64)
    s = (v / (k + 1 - v)).sum()
    return k * (1 - b) * s / (1 - k * b * s / avg_len)


def document(text, avg_len):
    return {"text": text, "model": "qdrant/bm25", "options": {"k": K, "b": B, "avg_len": avg_len}}


def load(docs, avg_len):
    call("DELETE", f"/collections/{COLLECTION}")
    call("PUT", f"/collections/{COLLECTION}", {"sparse_vectors": {"words": {"modifier": "idf"}}})
    for at in range(0, len(docs), 500):
        points = [{"id": d["id"], "vector": {"words": document(d["text"], avg_len)}} for d in docs[at : at + 500]]
        call("PUT", f"/collections/{COLLECTION}/points?wait=true", {"points": points})
    count = call("POST", f"/collections/{COLLECTION}/points/count", {"exact": True})["count"]
    if count != len(docs):
        raise RuntimeError(f"{count} points stored, expected {len(docs)}")


def stored_lengths(avg_len):
    found, offset = [], None
    while True:
        page = call("POST", f"/collections/{COLLECTION}/points/scroll",
                    {"limit": 1000, "with_vector": True, "with_payload": False, "offset": offset})
        found += [length_from(p["vector"]["words"]["values"], avg_len) for p in page["points"]]
        offset = page.get("next_page_offset")
        if offset is None:
            return found


def main():
    docs, asks = articles(), questions()
    load(docs, FIRST_AVG_LEN)
    avg_len = float(np.mean(stored_lengths(FIRST_AVG_LEN)))
    load(docs, avg_len)
    rows = []
    for q in asks:
        start = time.perf_counter()
        body = {"query": document(q["text"], avg_len), "using": "words", "limit": TOP_K, "params": {"exact": True}}
        points = call("POST", f"/collections/{COLLECTION}/points/query", body)["points"]
        ms = 1000 * (time.perf_counter() - start)
        rows.append({"query_id": str(q["id"]), "pass": 0, "ids": [str(p["id"]) for p in points], "client_ms": ms})
    write_jsonl(OUT / "bm25" / "results.jsonl", rows)
    write_json(OUT / "bm25" / "meta.json", {
        "name": KEYWORDS, "source": "keywords", "k": K, "b": B, "avg_len": avg_len,
        "search_ms_p50": float(np.median([r["client_ms"] for r in rows])),
    })
    print(f"bm25: {len(rows)} questions, average article length {avg_len:.1f} words")


if __name__ == "__main__":
    main()
