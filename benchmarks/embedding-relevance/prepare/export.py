"""Writes the finished hosted models as Parquet files to share: export.py [NAME ...]

WORK/parquet/<model>/articles.parquet   id, vector, title, url, text
WORK/parquet/<model>/questions.parquet  id, vector, set, text, right (ids of the right articles)
WORK/parquet/<model>/about.json         the model, its prefixes, dimensions and tokens
WORK/parquet/README.md                  what the files are and how to load them

The vectors are the ones the benchmark searches: float32, scaled to length 1.
"""
import json
import sys

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

from common import HOSTED, WORK, articles, hosted_models, questions, write_json
from data import REVISION
from experiments import table

ABOUT = ["name", "provider", "api_model", "dims", "articles", "tokens", "articles_cut", "max_tokens",
         "query_prompt", "doc_prompt", "embedded_until", "terms"]

README = """# WixQA embeddings

Ready-made vectors for the 6,221 help articles and 400 questions of
[WixQA](https://huggingface.co/datasets/Wix/WixQA) (revision `{revision}`), one folder per model.
No API key is needed to load them or to search with the 400 questions.

{models}

- `articles.parquet`: `id`, `vector`, `title`, `url`, `text`
- `questions.parquet`: `id`, `vector`, `set`, `text`, `right` (the ids of the right articles)
- `about.json`: the model's settings, with the prefix put before each text, if any

The vectors are float32 and scaled to length 1. Compare them with cosine similarity.

## Load a model into Qdrant

```bash
docker run -p 6333:6333 qdrant/qdrant
pip install qdrant-client pyarrow
```

```python
{example}```

A new question has to be embedded by the same model, with the `query_prompt` from `about.json` in
front. That needs an API key for that model.

## Terms

The articles and questions are from WixQA by Wix, under the MIT license. The vectors were made with
each provider's API. The providers do not allow using them to build competing models. Read the
terms linked in each `about.json` before you use them for anything else.
"""

EXAMPLE = '''import pyarrow.parquet as pq
from qdrant_client import QdrantClient, models

folder = "{name}"
client = QdrantClient("http://localhost:6333")
articles = pq.read_table(f"{{folder}}/articles.parquet").to_pylist()
questions = pq.read_table(f"{{folder}}/questions.parquet").to_pylist()

client.create_collection(folder, vectors_config=models.VectorParams(
    size=len(articles[0]["vector"]), distance=models.Distance.COSINE))
client.upload_points(folder, (models.PointStruct(
    id=a["id"], vector=a["vector"], payload={{"title": a["title"], "url": a["url"], "text": a["text"]}})
    for a in articles), wait=True)

question = questions[0]
print(question["text"], "right:", question["right"])
for hit in client.query_points(folder, query=question["vector"], limit=5).points:
    print(hit.id, round(hit.score, 3), hit.payload["title"])
'''


def export(m, source, target, docs, asked):
    """Writes one model's folder. Row order is the id order, so vectors and texts cannot drift apart."""
    vectors = {"articles": np.load(source / "docs.npy"), "questions": np.load(source / "questions.npy")}
    for name, rows, columns in [("articles", docs, ["title", "url", "text"]), ("questions", asked, ["set", "text", "right"])]:
        if len(rows) != len(vectors[name]) or [r["id"] for r in rows] != list(range(len(rows))):
            raise SystemExit(f"error: {m['name']}: the {name} do not match the vectors")
        target.mkdir(parents=True, exist_ok=True)
        tmp = target / "part.tmp"
        pq.write_table(table(vectors[name], **{c: pa.array([r[c] for r in rows]) for c in columns}), tmp, compression="zstd")
        tmp.replace(target / f"{name}.parquet")
    write_json(target / "about.json", {k: m.get(k) for k in ABOUT})


def main(names=()):
    docs, asked = articles(), questions()
    for m in hosted_models(names):
        source = HOSTED / m["name"]
        if not (source / "meta.json").exists():
            print(f"{m['name']}: not finished, left out")
            continue
        export(json.loads((source / "meta.json").read_text()), source, WORK / "parquet" / m["name"], docs, asked)
        size = sum(f.stat().st_size for f in (WORK / "parquet" / m["name"]).iterdir())
        print(f"{m['name']}: {size / 1e6:.0f} MB")
    done = [m["name"] for m in hosted_models() if (WORK / "parquet" / m["name"] / "about.json").exists()]
    if not done:
        raise SystemExit("error: no hosted model is finished yet, run 'run.sh hosted full' first")
    (WORK / "parquet" / "README.md").write_text(README.format(
        revision=REVISION, models="\n".join(f"- `{n}`" for n in done), example=EXAMPLE.format(name=done[0])))
    print(f"Files: {WORK / 'parquet'}")


if __name__ == "__main__":
    main(sys.argv[1:])
