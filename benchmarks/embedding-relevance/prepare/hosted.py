"""Embeds the articles and questions with hosted models. Paid ones have a spending cap in USD
(`usd` in hosted.json). Free ones have their provider's free limits there instead.

    hosted.py plan  [NAME ...]   tokens, calls and time next to the free limits. Sends nothing.
    hosted.py trial [NAME ...]   20 articles, the longest included, and 5 questions
    hosted.py full  [NAME ...]   everything that is still missing
    hosted.py time  [NAME ...]   the same 200 articles, 20 per call, and 50 questions, one per call, to
                                 every model in turn. Saves WORK/hosted/<model>/timing.json

Every reply is saved in WORK/hosted/<model>/parts as it arrives, and a later run skips what is
there, so no text is paid for or counted twice. WORK/hosted/<model>/usage.jsonl counts each call
before it is sent. A run does not start if it needs more than 80% of the free tokens left, and it
uses at most 80% of a daily limit, then stops until the next day.

Keys come from the environment only (hosted.json names the variables) and are never printed.
"""
import base64
import json
import math
import os
import random
import sys
import time
import urllib.error
import urllib.request

import numpy as np

from common import HOSTED, articles, hosted_models, questions, read_jsonl, write_json
from embed import checked

SHARE = 0.8  # of what is left, in total and per day
MINUTE_SHARE = 0.9
CHARS_PER_TOKEN = 3.5  # low on purpose: English help text has about 4.6, so this guesses high
TIMED = 20  # questions sent one at a time, for the timing
TRIES = 5


class Stop(Exception):
    """A limit or a refusal. What was saved stays, and the next run goes on from there."""


def guess(text):
    return math.ceil(len(text) / CHARS_PER_TOKEN) + 8


def calls_a_minute(limits):
    """The full number when it is tiny, since the meter counts 61 seconds, otherwise a bit less."""
    n = limits["requests_per_minute"]
    return n if n < 10 else int(MINUTE_SHARE * n)


def post(url, headers, body, key):
    """Returns the reply as JSON. Errors never contain the key."""
    request = urllib.request.Request(url, json.dumps(body).encode(), {"Content-Type": "application/json", **headers})
    try:
        with urllib.request.urlopen(request, timeout=120) as r:
            return 200, json.loads(r.read()), None
    except urllib.error.HTTPError as e:
        return e.code, e.read()[:400].decode(errors="replace").replace(key, "[key]"), e.headers.get("Retry-After")
    except (urllib.error.URLError, TimeoutError) as e:
        return 0, str(e).replace(key, "[key]"), None


def perplexity(m, texts, kind, key):
    """Its vectors come as signed bytes, one per dimension. There is no float format."""
    base = os.environ.get("PERPLEXITY_BASE_URL") or "https://api.perplexity.ai/v1"
    body = {"input": texts, "model": m["api_model"], "input_type": kind, "encoding_format": "base64_int8"}
    code, reply, wait = post(f"{base}/embeddings", {"Authorization": f"Bearer {key}"}, body, key)
    if code != 200:
        return code, reply, wait
    rows = sorted(reply["data"], key=lambda d: d["index"])
    vectors = [np.frombuffer(base64.b64decode(d["embedding"]), dtype=np.int8) for d in rows]
    return 200, (vectors, (reply.get("usage") or {}).get("total_tokens") or sum(map(guess, texts))), None


def openai(m, texts, kind, key):
    base = os.environ.get("OPENAI_BASE_URL") or "https://api.openai.com/v1"
    body = {"input": texts, "model": m["api_model"], "encoding_format": "float"}
    code, reply, wait = post(f"{base}/embeddings", {"Authorization": f"Bearer {key}"}, body, key)
    if code != 200:
        return code, reply, wait
    rows = sorted(reply["data"], key=lambda d: d["index"])
    return 200, ([d["embedding"] for d in rows], reply["usage"]["total_tokens"]), None


def cut(texts, limit):
    """OpenAI refuses a text above its limit, so cut those here, with its own tokenizer.
    Returns the texts and how many were cut."""
    out, count = [], 0
    for t in texts:
        if len(t) > 2 * limit:  # shorter ones cannot reach the limit in plain English
            import tiktoken

            coder = tiktoken.get_encoding("cl100k_base")
            tokens = coder.encode(t, disallowed_special=())
            if len(tokens) > limit:
                t, count = coder.decode(tokens[:limit - 2]), count + 1
        out.append(t)
    return out, count


def gemini(m, texts, kind, key):
    base = os.environ.get("GEMINI_BASE_URL") or "https://generativelanguage.googleapis.com/v1beta"
    name = f"models/{m['api_model']}"
    body = {"requests": [{"model": name, "content": {"parts": [{"text": t}]}} for t in texts]}
    code, reply, wait = post(f"{base}/{name}:batchEmbedContents", {"x-goog-api-key": key}, body, key)
    if code != 200:
        return code, reply, wait
    tokens = (reply.get("usageMetadata") or {}).get("promptTokenCount") or sum(map(guess, texts))
    return 200, ([e["values"] for e in reply["embeddings"]], tokens), None


SEND = {"perplexity": (perplexity, 500), "openai": (openai, 500), "gemini": (gemini, 100)}  # and the most texts per call


class Meter:
    """Counts calls and tokens on disk and waits for room in the limits."""

    def __init__(self, path, limits, clock=time.time, sleep=time.sleep, price=0):
        """`price` is USD per million tokens, for a model with a `usd` limit."""
        self.path, self.limits, self.clock, self.sleep, self.price = path, limits, clock, sleep, price
        path.parent.mkdir(parents=True, exist_ok=True)
        self.rows = read_jsonl(path) if path.exists() else []

    def used(self, field, seconds=None):
        since = self.clock() - seconds if seconds else 0
        return sum(r[field] for r in self.rows if r["at"] > since)

    def add(self, calls, tokens):
        row = {"at": self.clock(), "calls": calls, "tokens": tokens}
        with open(self.path, "a") as f:
            f.write(json.dumps(row) + "\n")
            f.flush()
            os.fsync(f.fileno())
        self.rows.append(row)

    def left_today(self):
        day = self.limits.get("requests_per_day")
        return math.inf if day is None else int(SHARE * day) - self.used("calls", 86400)

    def reserve(self, tokens):
        """Waits until the call fits, then counts it. Counted even if the call then fails."""
        total = self.limits.get("free_tokens")
        if total and self.used("tokens") + tokens > SHARE * total:
            raise Stop(f"{SHARE:.0%} of the free tokens are used")
        most = self.limits.get("usd")
        if most and (self.used("tokens") + tokens) * self.price / 1e6 > most:
            raise Stop(f"the spending cap of ${most:.2f} is reached")
        if self.left_today() < 1:
            raise Stop(f"{SHARE:.0%} of today's free calls are used. Run it again tomorrow to go on")
        per_minute = calls_a_minute(self.limits)
        room = MINUTE_SHARE * self.limits["tokens_per_minute"]
        # A text above the minute's room can only go alone, after a quiet minute.
        while self.used("calls", 61) >= per_minute or (self.used("tokens", 61) and self.used("tokens", 61) + tokens > room):
            self.sleep(1)
        self.add(1, tokens)


def send(m, texts, kind, meter, key):
    """One call, with retries. Returns unit vectors, tokens and seconds."""
    expected = sum(map(guess, texts))
    for attempt in range(TRIES):
        meter.reserve(expected)
        start = time.perf_counter()
        code, reply, wait = SEND[m["provider"]][0](m, texts, kind, key)
        seconds = time.perf_counter() - start
        if code == 200:
            vectors, tokens = reply
            meter.add(0, tokens - expected)
            return checked(vectors, len(texts)), tokens, seconds
        empty = "insufficient_quota" in reply or "credit_balance_exhausted" in reply
        if empty or (code not in (0, 408, 429) and code < 500):
            raise Stop(f"the provider refused the call ({code}): {reply}")
        print(f"  {code or 'no answer'}, try {attempt + 1} of {TRIES}: {reply[:200]}", flush=True)
        if attempt + 1 < TRIES:
            meter.sleep(min(float(wait), 300) if wait and wait.replace(".", "", 1).isdigit() else 15 * 2**attempt)
    raise Stop(f"no success after {TRIES} tries")


def pack(rows, texts, most, tokens):
    """Groups rows, in order, into calls of at most `most` texts and about `tokens` tokens."""
    out, size = [], 0
    for i in rows:
        n = guess(texts[i])
        if not out or len(out[-1]) == most or size + n > tokens:
            out.append([])
            size = 0
        out[-1].append(i)
        size += n
    return out


def spread(texts, count):
    """Rows spread over the lengths, shortest and longest included."""
    order = sorted(range(len(texts)), key=lambda i: (len(texts[i]), i))
    return [order[round(k * (len(texts) - 1) / (count - 1))] for k in range(count)]


def load(folder, kind):
    """What is already saved: row -> vector, and each part's figures."""
    vectors, parts = {}, []
    for path in sorted((folder / "parts").glob(f"{kind}-*.npz")):
        p = np.load(path)
        vectors.update(zip(p["rows"].tolist(), p["vectors"]))
        parts.append({"rows": len(p["rows"]), "tokens": int(p["tokens"]), "seconds": float(p["seconds"])})
    return vectors, parts


def texts_of(m):
    docs = [m["doc_prompt"] + a["text"] for a in articles()]
    if m["provider"] == "openai":
        docs, _ = cut(docs, m["max_tokens"])
    return {"document": docs, "query": [m["query_prompt"] + q["text"] for q in questions()]}


def articles_cut(m, parts):
    if m["provider"] == "openai":
        return cut([m["doc_prompt"] + a["text"] for a in articles()], m["max_tokens"])[1]
    # Only a call with one article shows that article's own count.
    return sum(p["rows"] == 1 and p["tokens"] >= m["max_tokens"] for p in parts)


def calls_for(m, texts, folder, trial):
    """The calls still to make, as (kind, rows)."""
    most = SEND[m["provider"]][1]
    limits = m["limits"]
    # Even calls: a minute's tokens spread over a minute's calls.
    size = MINUTE_SHARE * limits["tokens_per_minute"] / calls_a_minute(limits)
    out = []
    asked, docs = load(folder, "query")[0], load(folder, "document")[0]
    alone = [i for i in range(5 if trial else TIMED) if i not in asked]
    out += [("query", [i]) for i in alone]
    if not trial:
        rest = [i for i in range(TIMED, len(texts["query"])) if i not in asked]
        out += [("query", b) for b in pack(rest, texts["query"], most, size)]
    rows = spread(texts["document"], 20) if trial else range(len(texts["document"]))
    missing = sorted((i for i in rows if i not in docs), key=lambda i: (len(texts["document"][i]), i))
    return out + [("document", b) for b in pack(missing, texts["document"], most, size)]


def plan(m, texts, folder, trial):
    """Prints what a run needs next to the free limits. Returns its calls, or stops."""
    calls = calls_for(m, texts, folder, trial)
    meter = Meter(folder / "usage.jsonl", m["limits"])
    tokens = sum(guess(texts[kind][i]) for kind, rows in calls for i in rows)
    limits = m["limits"]
    minutes = max(len(calls) / calls_a_minute(limits),
                  tokens / (MINUTE_SHARE * limits["tokens_per_minute"]))
    print(f"{m['name']}: {len(calls):,} calls, at most about {tokens:,} tokens, about {minutes / 60:.1f} hours of sending")
    print(f"  used so far: {meter.used('calls'):,} calls, {meter.used('tokens'):,} tokens")
    if limits.get("free_tokens"):
        left = limits["free_tokens"] - meter.used("tokens")
        print(f"  free tokens left: {left:,}. This needs {tokens / max(left, 1):.1%} of them")
        if tokens > SHARE * left:
            raise Stop(f"this needs more than {SHARE:.0%} of the free tokens left")
    if limits.get("usd"):
        price = m["paid_usd_per_million_tokens"] / 1e6
        cost, spent = tokens * price, meter.used("tokens") * price
        print(f"  NOT FREE: at most about ${cost:.2f}, with ${spent:.2f} spent so far. It stops at ${limits['usd']:.2f}")
        if cost + spent > limits["usd"]:
            raise Stop("this needs more than the spending cap")
    if limits.get("requests_per_day"):
        day = int(SHARE * limits["requests_per_day"])
        print(f"  free calls: {limits['requests_per_day']:,} a day. This uses at most {day:,} a day, so {math.ceil(len(calls) / day)} day(s)")
    return calls


def finish(m, texts, folder):
    """Joins the parts into the files the measuring step reads, once nothing is missing."""
    found = {kind: load(folder, kind) for kind in texts}
    if any(len(found[kind][0]) != len(texts[kind]) for kind in texts):
        return False
    for kind, name in [("document", "docs"), ("query", "questions")]:
        np.save(folder / f"{name}.npy", checked(np.stack([found[kind][0][i] for i in range(len(texts[kind]))]), len(texts[kind])))
    parts = found["document"][1]
    alone = [1000 * p["seconds"] for p in found["query"][1] if p["rows"] == 1]
    write_json(folder / "meta.json", {
        **m, "source": "hosted", "hf": None, "license": "hosted, not open",
        "dims": len(found["query"][0][0]), "articles": len(texts["document"]),
        "tokens": sum(p["tokens"] for p in parts),
        "articles_cut": articles_cut(m, parts),
        "embed_seconds": sum(p["seconds"] for p in parts),
        "embed_ms_per_article": 1000 * sum(p["seconds"] for p in parts) / len(texts["document"]),
        "embed_ms_per_question": float(np.median(alone)),
        "embedded_until": time.strftime("%Y-%m-%d"),
    })
    return True


def run(m, trial):
    key = (os.environ.get(m["key"]) or "").strip()
    if not key:
        raise Stop(f"{m['key']} is not set")
    folder = HOSTED / m["name"]
    if (folder / "meta.json").exists():
        print(f"{m['name']}: already embedded")
        return
    texts = texts_of(m)
    calls = plan(m, texts, folder, trial)
    if not trial and not load(folder, "document")[0]:
        raise Stop("run the trial first")
    meter = Meter(folder / "usage.jsonl", m["limits"], price=m["paid_usd_per_million_tokens"])
    (folder / "parts").mkdir(parents=True, exist_ok=True)
    said = time.monotonic()
    for n, (kind, rows) in enumerate(calls, 1):
        vectors, tokens, seconds = send(m, [texts[kind][i] for i in rows], kind, meter, key)
        tmp = folder / "part.tmp.npz"
        np.savez(tmp, rows=rows, vectors=vectors, tokens=tokens, seconds=seconds)
        tmp.replace(folder / "parts" / f"{kind}-{rows[0]:06}.npz")
        if time.monotonic() - said > 60:
            said = time.monotonic()
            print(f"  {n:,} of {len(calls):,} calls", flush=True)
    if trial:
        docs, parts = load(folder, "document")
        asked, singles = load(folder, "query")
        print(f"  ok: {len(docs)} articles, {len(asked)} questions, {len(next(iter(docs.values())))} dims, "
              f"question {np.median([1000 * p['seconds'] for p in singles]):.0f} ms, {meter.used('tokens'):,} tokens used")
    elif finish(m, texts, folder):
        print(f"{m['name']}: done, {meter.used('calls'):,} calls and {meter.used('tokens'):,} tokens in all")


def timed(names, count=200, per_call=20, asked=50):
    """Times every model on the same calls, one at a time. The models take turns, so a slow
    minute on the network reaches all of them. Waiting for limits and failed tries is left out."""
    chosen = []
    for m in hosted_models(names):
        key = (os.environ.get(m["key"]) or "").strip()
        if not key:
            raise Stop(f"{m['key']} is not set")
        meter = Meter(HOSTED / m["name"] / "usage.jsonl", m["limits"], price=m["paid_usd_per_million_tokens"])
        chosen.append((m, texts_of(m), meter, key, {"query": [], "document": []}))
    rows = random.Random(0).sample(range(len(chosen[0][1]["document"])), count)
    calls = [("query", [i]) for i in range(asked)]
    calls += [("document", rows[at : at + per_call]) for at in range(0, count, per_call)]
    for n, (kind, some) in enumerate(calls):
        turn = n % len(chosen)
        for m, texts, meter, key, ms in chosen[turn:] + chosen[:turn]:
            ms[kind].append(1000 * send(m, [texts[kind][i] for i in some], kind, meter, key)[2])
    for m, _, _, _, ms in chosen:
        found = {
            "at": time.strftime("%Y-%m-%d %H:%M"), "articles": count, "articles_per_call": per_call, "questions": asked,
            "embed_ms_per_article": sum(ms["document"]) / count,
            "embed_ms_per_question": float(np.median(ms["query"])),
            "article_calls_ms": ms["document"], "question_calls_ms": ms["query"],
        }
        write_json(HOSTED / m["name"] / "timing.json", found)
        print(f"{m['name']}: {found['embed_ms_per_article']:.1f} ms per article, {found['embed_ms_per_question']:.0f} ms per question "
              f"(calls: {min(ms['document']):.0f} to {max(ms['document']):.0f} ms, questions: {min(ms['query']):.0f} to {max(ms['query']):.0f} ms)")


def main(action, names):
    if action == "time":
        try:
            return timed(names)
        except Stop as e:
            raise SystemExit(f"stopped: {e}")
    stopped = []
    for m in hosted_models(names):
        try:
            if action == "plan":
                plan(m, texts_of(m), HOSTED / m["name"], False)
                print(f"  {m['key']}: {'set' if (os.environ.get(m['key']) or '').strip() else 'NOT SET'}")
            else:
                run(m, action == "trial")
        except Stop as e:
            stopped.append(m["name"])
            print(f"{m['name']}: stopped: {e}", flush=True)
    if stopped:
        raise SystemExit(f"not finished: {', '.join(stopped)}")


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] not in ("plan", "trial", "full", "time"):
        raise SystemExit(__doc__)
    main(sys.argv[1], sys.argv[2:])
