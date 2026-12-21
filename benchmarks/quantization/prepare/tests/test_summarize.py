import json

import pytest

from summarize import bytes_per_vector, exact_recall, golden_note, short_label, summarize_rows


@pytest.mark.parametrize(
    "build, expected",
    [
        ({"name": "f"}, (4096, None)),
        ({"name": "h", "datatype": "float16"}, (2048, None)),
        ({"name": "t16", "datatype": "turbo16"}, (2048, None)),
        ({"name": "t8", "datatype": "turbo8"}, (1024, None)),
        ({"name": "t4", "datatype": "turbo4"}, (512, None)),
        ({"name": "s", "quantization": {"scalar": {"type": "int8"}}}, (4096, 1024)),
        ({"name": "t", "quantization": {"turbo": {}}}, (4096, 512)),
        ({"name": "t1", "quantization": {"turbo": {"bits": "bits1"}}}, (4096, 128)),
        ({"name": "t15", "quantization": {"turbo": {"bits": "bits1_5"}}}, (4096, 192)),
        ({"name": "b", "quantization": {"binary": {}}}, (4096, 128)),
        ({"name": "b2", "quantization": {"binary": {"encoding": "two_bits"}}}, (4096, 256)),
        ({"name": "p", "quantization": {"product": {"compression": "x16"}}}, (4096, 256)),
        ({"name": "?", "quantization": {"something_new": {}}}, (4096, None)),
    ],
)
def test_estimated_bytes_per_vector_for_1024_dims(build, expected):
    assert bytes_per_vector(build, 1024) == expected


def test_golden_note_explains_the_exact_search_result():
    assert "matched the golden answers exactly" in golden_note("computed", 1.0)
    note = golden_note("user", 0.62)
    assert "0.62" in note and "best any build can reach" in note
    assert golden_note("user", None) == ""


def row(build, recall, qps, p99, label):
    # The results.csv columns this benchmark reads (SPEC.md section 6).
    return {"run": "q", "build": build, "group": "", "label": label, "top_k": "10",
            "recall": str(recall), "qps": str(qps), "client_ms_p99": str(p99), "client_ms_p50": str(p99 / 2)}


def test_summary_reports_best_recall_and_fastest_point_at_the_target():
    rows = [
        row("a", 0.90, 1000, 2.0, "hnsw_ef=16 top_k=10"),
        row("a", 0.96, 800, 3.0, "hnsw_ef=32 top_k=10"),
        row("a", 0.99, 500, 4.0, "hnsw_ef=64 top_k=10"),
        row("b", 0.80, 3000, 1.0, "hnsw_ef=16 top_k=10"),
    ]
    summary = {s["build"]: s for s in summarize_rows(rows, target_recall=0.95)}

    assert summary["a"]["best_recall"] == pytest.approx(0.99)
    assert summary["a"]["qps_at_target"] == pytest.approx(800)
    assert summary["a"]["p99_at_target"] == pytest.approx(3.0)
    assert summary["a"]["params_at_target"] == "hnsw_ef=32"
    assert summary["b"]["best_recall"] == pytest.approx(0.80)
    assert summary["b"]["qps_at_target"] is None


def test_short_label_drops_only_top_k():
    assert short_label("hnsw_ef=64 oversampling=2 rescore=true top_k=10") == "hnsw_ef=64 oversampling=2 rescore=true"


def test_exact_recall_is_read_from_the_sanity_report(tmp_path):
    assert exact_recall(tmp_path) is None
    folder = tmp_path / "report" / "sanity"
    folder.mkdir(parents=True)
    (folder / "results.csv").write_text("run,build,group,label,top_k,points,queries,recall,qps\n"
                                        "q-sanity,float32,,exact=true top_k=10,10,100,5,1,50\n")
    assert exact_recall(tmp_path) == 1.0


def test_main_writes_summary_and_html_without_clashing_with_jingras_files(tmp_path):
    import summarize

    meta = {"name": "q", "dims": 8, "top_k": 10, "target_recall": 0.95,
            "builds": [{"name": "a", "group": "baseline"}], "counts": {"data": 100, "queries": 5, "golden_source": "computed"}}
    (tmp_path / "benchmark.json").write_text(json.dumps(meta))
    jingra = tmp_path / "report" / "jingra"
    jingra.mkdir(parents=True)
    rows = [row("a", 0.99, 500, 4.0, "hnsw_ef=64 top_k=10")]
    header = list(rows[0])
    (jingra / "results.csv").write_text(",".join(header) + "\n" + ",".join(rows[0][h] for h in header) + "\n")
    (jingra / "summary.md").write_text("jingra's own")

    summarize.main(str(tmp_path))

    assert "| a | baseline |" in (tmp_path / "report" / "summary.md").read_text()
    assert (tmp_path / "report" / "report.html").exists()
    assert (jingra / "summary.md").read_text() == "jingra's own"
