"""Downloads WixQA at a pinned revision and writes work/data/articles.jsonl and questions.jsonl.

Article and question ids become row numbers, so every tool shares one id space. The original
article id is kept as `source_id`.
"""
import hashlib
import json
import urllib.request

from common import DATA, QUESTION_SETS, read_jsonl, write_jsonl

REVISION = "d662dc42479c14e202eccd832f8c4b66a035c4cc"
BASE = f"https://huggingface.co/datasets/Wix/WixQA/resolve/{REVISION}/"
SHA256 = {
    "wix_kb_corpus/wix_kb_corpus.jsonl": "46b852c60b85fb1828e7c6118bb56ba796eba99120a6b69c6b984c06e1c5e1fe",
    "wixqa_expertwritten/test.jsonl": "a1bb6888a8394f980bc88f0d09b873fcd283ff4c9782600bc203f8103c2f1bad",
    "wixqa_simulated/test.jsonl": "9a2b9f42c081467b3de5bd92511e770bca3cc7977f169526fd78dd3c985ac4a8",
}


def fetch(name):
    path = DATA / "raw" / name.replace("/", "__")
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        with urllib.request.urlopen(BASE + name, timeout=120) as r:
            body = r.read()
        found = hashlib.sha256(body).hexdigest()
        if found != SHA256[name]:
            raise SystemExit(f"error: {name} has SHA-256 {found}, expected {SHA256[name]}")
        path.write_bytes(body)
    return read_jsonl(path)


def convert(corpus, sets):
    """Articles and questions with row-number ids. Every label must name an article."""
    articles = [
        {"id": i, "source_id": a["id"], "title": a["title"], "url": a["url"], "text": a["contents"]}
        for i, a in enumerate(corpus)
    ]
    row = {a["source_id"]: a["id"] for a in articles}
    if len(row) != len(articles):
        raise ValueError("duplicate article ids")
    questions = []
    for name, rows in sets.items():
        for q in rows:
            right = sorted({row[a] for a in q["article_ids"]})
            if not right:
                raise ValueError(f"question without a right answer: {q['question'][:80]}")
            questions.append({"id": len(questions), "set": name, "text": q["question"], "right": right})
    return articles, questions


if __name__ == "__main__":
    corpus = fetch("wix_kb_corpus/wix_kb_corpus.jsonl")
    found = convert(corpus, {s: fetch(f"wixqa_{s}/test.jsonl") for s in QUESTION_SETS})
    write_jsonl(DATA / "articles.jsonl", found[0])
    write_jsonl(DATA / "questions.jsonl", found[1])
    print(json.dumps({"articles": len(found[0]), "questions": len(found[1]), "revision": REVISION}))
