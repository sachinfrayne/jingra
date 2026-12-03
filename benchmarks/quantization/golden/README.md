# Golden answers

The correct top results for every query, used to measure recall.

**You don't need to put anything here.** If this folder has no answers, or the answers were
computed for different data, queries, distance or `top_k`, the run computes them by brute
force (exact search over every vector) and writes them here as `golden.jsonl`, with
`fingerprint.json` recording what they were computed from.

To measure against **your own** correct answers instead (for example human relevance labels),
put a `.jsonl` file here with one line per query and no `fingerprint.json`:

    {"query_id": "q-1", "neighbors": ["doc-7", "doc-3", "doc-12"]}

Ids must match the ids in `queries/` and `data/`. Your files are never overwritten. Exact
search will not match human labels perfectly, so the run reports the recall exact search
reaches against them as the best any variant can do, instead of stopping.

The shipped `golden.jsonl` holds the brute-force answers for the example data.
