"""Embeds the articles and questions with local models.

    embed.py [--trial N] [--legacy] [NAME ...]

Writes OUT/vectors/<model>/docs.npy, questions.npy and meta.json. Finished groups of articles
are saved in parts/ as they are done, so a stopped run continues where it left off.
--trial N embeds only N articles and 5 questions, checks the vectors, and saves nothing.
--legacy runs the models marked `legacy` in models.json, whose own code needs an older version of
transformers (requirements-embed-legacy.txt). Without it, those models are left out.
"""
import argparse
import gc
import json
import platform
import shutil
import subprocess
import sys
import time
from pathlib import Path

import numpy as np

from common import OUT, articles, models, questions, write_json

GROUP = 256  # articles per saved part
TOKENS_PER_BATCH = 16384  # padded tokens
MAX_BATCH = 32


def batches(lengths, tokens_per_batch=TOKENS_PER_BATCH, max_batch=MAX_BATCH):
    """Splits rows (already sorted by length) into runs whose padded size fits the budget."""
    out, current = [], []
    for i, n in enumerate(lengths):
        longest = max([n] + [lengths[j] for j in current])
        if current and (len(current) == max_batch or longest * (len(current) + 1) > tokens_per_batch):
            out.append(current)
            current = []
        current.append(i)
    return out + [current] if current else out


class Static:
    """A model2vec model: a table of token vectors, averaged. It has no input limit."""

    device, dtype = "cpu", "float32"

    def __init__(self, m):
        from huggingface_hub import snapshot_download
        from model2vec import StaticModel

        self.model = StaticModel.from_pretrained(snapshot_download(
            m["hf"], revision=m["revision"], allow_patterns=["*.safetensors", "*.json"]))

    def lengths(self, texts):
        return [len(self.model.tokenizer.encode(t, add_special_tokens=False).ids) for t in texts]

    def encode(self, texts):
        return self.model.encode(texts, max_length=None)


class Transformer:
    def __init__(self, m):
        import torch
        from sentence_transformers import SentenceTransformer

        self.torch = torch
        self.device = "mps" if torch.backends.mps.is_available() else "cuda" if torch.cuda.is_available() else "cpu"
        self.dtype = m.get("dtype", "float32")
        kwargs = {"dtype": getattr(torch, self.dtype)}
        extra = {}
        if m.get("code_revision"):
            kwargs["code_revision"] = m["code_revision"]
            extra = {"trust_remote_code": True, "config_kwargs": {"code_revision": m["code_revision"]}}
        self.model = SentenceTransformer(m["hf"], revision=m["revision"], device=self.device, model_kwargs=kwargs, **extra)
        code = type(self.model[0].auto_model).__module__
        if m.get("code_revision") and m["code_revision"] not in code:
            raise RuntimeError(f"model code is {code}, expected revision {m['code_revision']}")
        self.model.max_seq_length = m["max_tokens"]

    def lengths(self, texts):
        tok = self.model.tokenizer
        tok = getattr(tok, "tokenizer", tok)
        return [len(x) for x in tok(texts, truncation=False, padding=False, verbose=False)["input_ids"]]

    def encode(self, texts):
        # An empty prompt, so a prompt from the model's own settings is never added a second time.
        out = self.model.encode(texts, prompt="", batch_size=len(texts), convert_to_numpy=True, show_progress_bar=False)
        if self.device == "mps":
            self.torch.mps.empty_cache()
        return out


def load(m):
    return Static(m) if m.get("kind") == "model2vec" else Transformer(m)


def checked(vectors, rows):
    """Unit-length float32 vectors. A NaN, a zero vector or a missing row stops the run."""
    v = np.asarray(vectors, dtype=np.float32)
    norm = np.linalg.norm(v, axis=1, keepdims=True)
    if v.shape[0] != rows or not np.isfinite(v).all() or (norm == 0).any():
        raise RuntimeError(f"bad vectors: shape {v.shape}, finite {np.isfinite(v).all()}")
    return v / norm


def embed_questions(engine, texts):
    """One question at a time, as a search box would send them. Returns vectors and milliseconds."""
    engine.encode(texts[:1])
    found, ms = [], []
    for t in texts:
        start = time.perf_counter()
        found.append(engine.encode([t])[0])
        ms.append(1000 * (time.perf_counter() - start))
    return checked(np.array(found), len(texts)), ms


def embed_articles(engine, texts, lengths, limit, folder, budget=TOKENS_PER_BATCH):
    order = sorted(range(len(texts)), key=lambda i: (lengths[i], i))
    capped = [min(lengths[i], limit or lengths[i]) for i in order]
    folder.mkdir(parents=True, exist_ok=True)
    engine.encode([texts[order[0]]])
    seconds, out = 0.0, None
    for at in range(0, len(order), GROUP):
        part = folder / f"{at:06}.npz"
        if not part.exists():
            rows = order[at : at + GROUP]
            start = time.perf_counter()
            found = [engine.encode([texts[rows[i]] for i in b]) for b in batches(capped[at : at + GROUP], budget)]
            spent = time.perf_counter() - start
            tmp = folder / "part.tmp.npz"
            np.savez(tmp, vectors=checked(np.concatenate(found), len(rows)), rows=rows, seconds=spent)
            tmp.replace(part)
            print(f"  {at + len(rows)}/{len(order)} articles, {spent:.1f}s", flush=True)
        saved = np.load(part)
        if out is None:
            out = np.zeros((len(order), saved["vectors"].shape[1]), dtype=np.float32)
        out[saved["rows"]] = saved["vectors"]
        seconds += float(saved["seconds"])
    return checked(out, len(order)), seconds


def run(m, trial=0):
    folder = OUT / "vectors" / m["name"]
    if not trial and (folder / "meta.json").exists():
        print(f"{m['name']}: already embedded")
        return
    docs = [m["doc_prompt"] + a["text"] for a in articles()]
    asks = [m["query_prompt"] + q["text"] for q in questions()]
    start = time.perf_counter()
    engine = load(m)
    print(f"{m['name']}: loaded in {time.perf_counter() - start:.1f}s on {engine.device}, {engine.dtype}", flush=True)
    lengths = engine.lengths(docs)
    limit = m["max_tokens"]
    if trial:
        # Spread over the lengths, the longest included, so memory problems show up here.
        by_length = sorted(range(len(docs)), key=lambda i: lengths[i])
        rows = [by_length[round(k * (len(docs) - 1) / (trial - 1))] for k in range(trial)]
        rate = []
        for i in rows:
            start = time.perf_counter()
            v = checked(engine.encode([docs[i]]), 1)
            rate.append((min(lengths[i], limit or lengths[i]), time.perf_counter() - start))
        _, ms = embed_questions(engine, asks[:5])
        # Padding must not change a vector: the same articles together and one at a time.
        some = [docs[i] for i in rows[: trial // 2]]
        together, alone = checked(engine.encode(some), len(some)), checked(np.concatenate([engine.encode([t]) for t in some]), len(some))
        same = float((together * alone).sum(axis=1).min())
        if same < 0.999:
            raise RuntimeError(f"batching changes the vectors: lowest cosine {same:.4f}")
        tokens = sum(min(n, limit or n) for n in lengths)
        guess = tokens * sum(s for _, s in rate[1:]) / sum(n for n, _ in rate[1:])
        print(f"  ok: {v.shape[1]} dims, longest {rate[-1][0]} tokens in {rate[-1][1]:.1f}s, "
              f"question {np.median(ms):.0f} ms, batch check {same:.5f}, all articles about {guess / 60:.1f} min", flush=True)
        return
    asked, question_ms = embed_questions(engine, asks)
    vectors, seconds = embed_articles(engine, docs, lengths, limit, folder / "parts",
                                      m.get("tokens_per_batch", TOKENS_PER_BATCH))
    np.save(folder / "docs.npy", vectors)
    np.save(folder / "questions.npy", asked)
    write_json(folder / "meta.json", {
        **m,
        "source": "local",
        "dims": vectors.shape[1],
        "articles": len(docs),
        "tokens": sum(lengths),
        "articles_cut": sum(n > limit for n in lengths) if limit else 0,
        "device": engine.device,
        "dtype": engine.dtype,
        "machine": platform.platform(),
        "embed_seconds": seconds,
        "embed_ms_per_article": 1000 * seconds / len(docs),
        "embed_ms_per_question": float(np.median(question_ms)),
    })
    shutil.rmtree(folder / "parts")
    print(f"{m['name']}: done, {1000 * seconds / len(docs):.1f} ms per article", flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("names", nargs="*")
    p.add_argument("--trial", type=int, default=0)
    p.add_argument("--legacy", action="store_true")
    a = p.parse_args()
    failed = []
    chosen = [m for m in models(a.names) if m.get("legacy", False) == a.legacy]
    if len(chosen) > 1:
        # A process per model, so one model's leftover memory never slows the next.
        flags = ["--trial", str(a.trial)] * bool(a.trial) + ["--legacy"] * a.legacy
        failed = [m["name"] for m in chosen if subprocess.run([sys.executable, __file__, *flags, m["name"]]).returncode]
        chosen = []
    for m in chosen:
        try:
            run(m, a.trial)
        except Exception as e:  # one broken model must not stop the others
            failed.append(m["name"])
            print(f"{m['name']}: FAILED: {type(e).__name__}: {str(e)[:500]}", flush=True)
        gc.collect()
        try:
            import torch

            if torch.backends.mps.is_available():
                torch.mps.empty_cache()
        except ImportError:
            pass
    if failed:
        raise SystemExit(f"failed: {', '.join(failed)}")
