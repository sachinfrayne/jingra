import json
import re

from report_html import build_report_data, frontier_flags, parse_param_key, render_html


def test_frontier_flags_for_throughput_mark_non_dominated_points():
    # (0.5, 100) is beaten by (0.6, 300) on both recall and throughput.
    points = [(0.5, 100.0), (0.6, 300.0), (0.7, 200.0), (0.9, 50.0)]
    assert frontier_flags(points, higher_is_better=True) == [False, True, True, True]


def test_frontier_flags_for_latency_prefer_lower_values():
    # (0.8, 3.0) is beaten by (0.9, 2.0); (0.5, 1.0) by (0.6, 0.5).
    points = [(0.5, 1.0), (0.6, 0.5), (0.9, 2.0), (0.8, 3.0)]
    assert frontier_flags(points, higher_is_better=False) == [False, True, True, False]


def test_frontier_flags_keep_one_of_identical_points():
    assert frontier_flags([(0.9, 100.0), (0.9, 100.0)], higher_is_better=True).count(True) == 1


def test_parse_param_key_handles_underscores_inside_names():
    assert parse_param_key("hnsw_ef=32_oversampling=2.0_rescore=true_size=10") == {
        "hnsw_ef": "32",
        "oversampling": "2.0",
        "rescore": "true",
        "size": "10",
    }
    assert parse_param_key("hnsw_ef=64_size=10") == {"hnsw_ef": "64", "size": "10"}


def row(variant, recall, qps, p99, key, p50=None):
    return {
        "dataset_name": variant,
        "recall": str(recall),
        "throughput": str(qps),
        "latency_p99": str(p99),
        "latency_median": str(p50 if p50 is not None else p99 / 2),
        "param_key": key,
    }


META = {
    "dims": 8,
    "top_k": 10,
    "target_recall": 0.95,
    "variants": [
        {"name": "float32", "group": "baseline"},
        {"name": "turbo-4bit", "group": "turbo", "quantization": {"turbo": {"bits": "bits4"}}},
        {"name": "never-ran", "group": "binary", "quantization": {"binary": {}}},
    ],
}
COUNTS = {"data": 100, "queries": 5, "golden_source": "computed"}


def test_report_data_keeps_config_order_groups_and_marks_frontiers():
    rows = [
        row("turbo-4bit", 0.90, 900, 2.0, "hnsw_ef=16_oversampling=1.0_rescore=false_size=10"),
        row("turbo-4bit", 0.99, 600, 3.0, "hnsw_ef=64_oversampling=2.0_rescore=true_size=10"),
        row("turbo-4bit", 0.95, 500, 4.0, "hnsw_ef=32_oversampling=2.0_rescore=true_size=10"),
        row("float32", 1.0, 400, 5.0, "hnsw_ef=64_size=10"),
    ]
    data = build_report_data(rows, META, COUNTS)

    names = [v["name"] for v in data["variants"]]
    assert names == ["float32", "turbo-4bit"], "config order, and variants with no results are left out"
    turbo = data["variants"][1]
    assert turbo["group"] == "turbo" and turbo["group_title"] == "TurboQuant"
    by_ef = {p["params"]["hnsw_ef"]: p for p in turbo["points"]}
    assert by_ef["16"]["frontier"]["throughput"] is True
    assert by_ef["64"]["frontier"]["throughput"] is True
    assert by_ef["32"]["frontier"]["throughput"] is False, "beaten by hnsw_ef=64 on both counts"
    assert by_ef["32"]["qps"] == 500.0 and by_ef["32"]["p99"] == 4.0
    assert data["top_k"] == 10 and data["counts"]["data"] == 100
    assert {s["variant"] for s in data["summary"]} == {"float32", "turbo-4bit", "never-ran"}


def embedded_json(html):
    match = re.search(r'<script type="application/json" id="report-data">(.*?)</script>', html, re.S)
    assert match, "the report data must be embedded in the page"
    return json.loads(match.group(1))


def test_rendered_page_embeds_the_data_and_round_trips_it():
    data = build_report_data([row("float32", 1.0, 400, 5.0, "hnsw_ef=64_size=10")], META, COUNTS)
    html = render_html(data)
    assert embedded_json(html) == data


def test_text_in_the_data_cannot_break_out_of_the_page():
    data = build_report_data([row("float32", 1.0, 400, 5.0, "x=</script><script>alert(1)</script>")], META, COUNTS)
    html = render_html(data)
    assert "<script>alert(1)" not in html
    assert embedded_json(html)["variants"][0]["points"][0]["params"]["x"] == "</script><script>alert(1)</script>"


def test_rendered_page_is_self_contained():
    html = render_html(build_report_data([row("float32", 1.0, 400, 5.0, "hnsw_ef=64_size=10")], META, COUNTS))
    assert "<script src" not in html and "<link" not in html
    assert not re.search(r"https?://", html.split('<script type="application/json"')[0]), "no external resources"
