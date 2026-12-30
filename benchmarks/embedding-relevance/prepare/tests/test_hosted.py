import base64
import json
import math
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

import numpy as np
import pytest

import hosted
import machine

KEY = "secret-test-value"
WIDE = {"requests_per_minute": 10**6, "tokens_per_minute": 10**9}


def texts_in(body):
    return body.get("input") or [r["content"]["parts"][0]["text"] for r in body["requests"]]


@pytest.fixture
def provider(monkeypatch, tmp_path):
    """Fake providers on localhost. `script` holds status codes to answer with first."""
    class Handler(BaseHTTPRequestHandler):
        script, seen = [], []

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            Handler.seen.append((self.path, dict(self.headers), body))
            code = Handler.script.pop(0) if Handler.script else 200
            texts = texts_in(body)
            made = [[float(len(t)), 1.0, 2.0] for t in texts]
            if body.get("encoding_format") == "base64_int8":
                made = [base64.b64encode(np.array(v, dtype=np.int8).tobytes()).decode() for v in made]
            if code != 200:
                reply = {"error": f"no, {KEY}"}
            elif "input" in body:  # out of order, as the index field allows
                reply = {"data": [{"index": i, "embedding": v} for i, v in enumerate(made)][::-1],
                         "usage": {"total_tokens": sum(map(len, texts)) // 5}}
            else:
                reply = {"embeddings": [{"values": v} for v in made],
                         "usageMetadata": {"promptTokenCount": sum(map(len, texts)) // 5}}
            self.send_response(code)
            self.end_headers()
            self.wfile.write(json.dumps(reply).encode())

        def log_message(self, *a):
            pass

    server = HTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    for name in ["PERPLEXITY", "GEMINI", "OPENAI"]:
        monkeypatch.setenv(f"{name}_BASE_URL", url)
        monkeypatch.setenv(f"{name}_API_KEY", KEY)
    monkeypatch.setattr(hosted, "HOSTED", tmp_path)
    monkeypatch.setattr(hosted, "articles", lambda: [{"text": "a" * (i + 1)} for i in range(60)])
    monkeypatch.setattr(hosted, "questions", lambda: [{"text": "q" * (i + 1)} for i in range(30)])
    monkeypatch.setattr(hosted.time, "sleep", lambda s: None)
    original = hosted.Meter.__init__
    monkeypatch.setattr(hosted.Meter, "__init__", lambda self, path, limits, price=0: original(self, path, limits, sleep=lambda s: None, price=price))
    yield Handler
    server.shutdown()


def model(provider, **limits):
    m = next(m for m in hosted.hosted_models() if m["provider"] == provider)
    return {**m, "limits": {**WIDE, **limits}}


def sent(handler):
    return [t for _, _, b in handler.seen for t in texts_in(b)]


@pytest.mark.parametrize("name", ["perplexity", "gemini", "openai"])
def test_trial_then_full_embeds_everything_once(provider, name, tmp_path, capsys):
    m = model(name)
    with pytest.raises(hosted.Stop, match="trial first"):
        hosted.run(m, False)
    hosted.run(m, True)
    assert len(sent(provider)) == 25
    hosted.run(m, True)
    assert len(sent(provider)) == 25
    hosted.run(m, False)
    assert len(sent(provider)) == len(set(sent(provider))) == 90
    docs = np.load(tmp_path / m["name"] / "docs.npy")
    want = np.array([len(m["doc_prompt"]) + i + 1 for i in range(60)])
    assert np.allclose(docs[:, 0] / docs[:, 1], want)
    assert json.loads((tmp_path / m["name"] / "meta.json").read_text())["source"] == "hosted"
    hosted.run(m, False)
    assert len(sent(provider)) == 90
    assert KEY not in capsys.readouterr().out
    assert not any(KEY in path for path, _, _ in provider.seen)


def test_retries_count_and_a_refusal_stops_without_the_key(provider, tmp_path):
    provider.script[:] = [429, 500]
    m = model("openai")
    hosted.run(m, True)
    meter = hosted.Meter(tmp_path / m["name"] / "usage.jsonl", m["limits"])
    assert meter.used("calls") == len(provider.seen)
    provider.script[:] = [401]
    with pytest.raises(hosted.Stop) as e:
        hosted.run(m, False)
    assert "401" in str(e.value) and KEY not in str(e.value)


def test_daily_limit_stops_and_the_next_run_goes_on(provider, tmp_path):
    m = model("gemini", requests_per_day=20)
    hosted.run(m, True)
    with pytest.raises(hosted.Stop, match="tomorrow"):
        hosted.run(m, False)
    assert len(provider.seen) == 16
    hosted.run({**m, "limits": WIDE}, False)
    assert len(sent(provider)) == len(set(sent(provider))) == 90


def test_the_spending_cap_stops_a_plan_and_a_run(provider, tmp_path):
    with pytest.raises(hosted.Stop, match="spending cap"):
        hosted.run(model("openai", usd=0.000001), True)
    assert not provider.seen
    meter = hosted.Meter(tmp_path / "u.jsonl", {**WIDE, "usd": 1.0}, price=0.5)
    meter.reserve(1_900_000)
    with pytest.raises(hosted.Stop, match="1.00"):
        meter.reserve(200_000)


def test_no_credit_left_stops_at_once(provider, monkeypatch):
    calls = []
    monkeypatch.setattr(hosted, "SEND", {"openai": (lambda *a: calls.append(1) or (429, "insufficient_quota", None), 500)})
    with pytest.raises(hosted.Stop, match="insufficient_quota"):
        hosted.run(model("openai"), True)
    assert len(calls) == 1


def test_refuses_to_start_above_the_share_of_free_tokens(provider):
    with pytest.raises(hosted.Stop, match="80%"):
        hosted.run(model("openai", free_tokens=100), True)
    assert not provider.seen


def test_timing_sends_every_model_the_same_calls(provider, tmp_path):
    hosted.timed([], count=20, per_call=10, asked=3)
    names = [m["name"] for m in hosted.hosted_models()]
    assert len(provider.seen) == 5 * len(names)
    for name in names:
        found = json.loads((tmp_path / name / "timing.json").read_text())
        assert (len(found["article_calls_ms"]), len(found["question_calls_ms"])) == (2, 3)
        assert found["embed_ms_per_article"] == pytest.approx(sum(found["article_calls_ms"]) / 20)
        assert not (tmp_path / name / "parts").exists()


def test_meter_waits_for_a_free_minute(tmp_path):
    now = [1000.0]
    meter = hosted.Meter(tmp_path / "u.jsonl", {"requests_per_minute": 3, "tokens_per_minute": 100},
                         clock=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s))
    for _ in range(3):
        meter.reserve(10)
    assert now[0] == 1000
    meter.reserve(10)
    assert now[0] >= 1061
    meter.reserve(500)  # larger than a minute's room: alone, after a quiet minute
    assert now[0] >= 1122
    assert math.isinf(meter.left_today())


def test_machine_check_names_what_to_quit():
    found = machine.apps("1048576 /Applications/Google Chrome.app/Contents/MacOS/x\n2097152 /Applications/Google Chrome.app/y/z\n1024 /bin/zsh\n")
    assert round(found["Google Chrome"], 2) == 3
    state = {"swap_gb": 0, "load": 0.5, "on_power": True, "low_power_mode": False, "apps_gb": found}
    assert machine.problems(state) == ["Google Chrome uses 3.0 GB. Quit it"]
    assert machine.problems({**state, "apps_gb": {}}) == []
