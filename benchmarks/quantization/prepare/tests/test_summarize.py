import pytest

from summarize import bytes_per_vector, golden_note, summarize_rows


@pytest.mark.parametrize(
    "variant, expected",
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
def test_estimated_bytes_per_vector_for_1024_dims(variant, expected):
    original, quantized = bytes_per_vector(variant, 1024)
    assert (original, quantized) == expected


def test_golden_note_explains_the_exact_search_result():
    assert "matched the golden answers exactly" in golden_note("computed", 1.0)
    note = golden_note("user", 0.62)
    assert "0.62" in note and "best any variant can reach" in note
    assert golden_note("user", None) == ""


def test_summary_reports_best_recall_and_fastest_point_at_the_target():
    rows = [
        {"dataset_name": "a", "recall": "0.90", "throughput": "1000", "latency_p99": "2.0", "param_key": "x"},
        {"dataset_name": "a", "recall": "0.96", "throughput": "800", "latency_p99": "3.0", "param_key": "y"},
        {"dataset_name": "a", "recall": "0.99", "throughput": "500", "latency_p99": "4.0", "param_key": "z"},
        {"dataset_name": "b", "recall": "0.80", "throughput": "3000", "latency_p99": "1.0", "param_key": "w"},
    ]
    summary = {s["variant"]: s for s in summarize_rows(rows, target_recall=0.95)}

    assert summary["a"]["best_recall"] == pytest.approx(0.99)
    assert summary["a"]["qps_at_target"] == pytest.approx(800)
    assert summary["a"]["params_at_target"] == "y"
    assert summary["b"]["best_recall"] == pytest.approx(0.80)
    assert summary["b"]["qps_at_target"] is None
