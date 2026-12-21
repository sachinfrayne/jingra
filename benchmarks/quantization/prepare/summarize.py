"""Writes report/summary.md and report/report.html from jingra's report/jingra/results.csv: one
row per build with its estimated memory, the best recall it reached, and the fastest setting
that meets the target recall.

Memory figures are estimates from each method's documented bits per dimension, not
measurements. They cover vector storage only (no HNSW graph, payload or overhead).
"""

import csv
import json
import sys
from pathlib import Path

DATATYPE_BYTES = {"float32": 4.0, "float16": 2.0, "turbo16": 2.0, "uint8": 1.0, "turbo8": 1.0, "turbo4": 0.5}
TURBO_BYTES = {"bits8": 1.0, "bits4": 0.5, "bits2": 0.25, "bits1_5": 1.5 / 8, "bits1": 1 / 8}
GOLDEN_SOURCES = {
    "computed": "exact answers computed by brute force",
    "reused": "exact brute-force answers (from golden/)",
    "user": "your own golden answers",
}
BINARY_BYTES = {"one_bit": 1 / 8, "one_and_half_bits": 1.5 / 8, "two_bits": 2 / 8}


def bytes_per_vector(build, dims):
    """(original vector bytes, quantized vector bytes or None) for one vector."""
    original = DATATYPE_BYTES.get(build.get("datatype", "float32"), 4.0) * dims
    q = build.get("quantization") or {}
    quantized = None
    if "scalar" in q:
        quantized = 1.0 * dims
    elif "turbo" in q:
        bits = (q["turbo"] or {}).get("bits", "bits4")
        quantized = TURBO_BYTES[bits] * dims if bits in TURBO_BYTES else None
    elif "binary" in q:
        encoding = (q["binary"] or {}).get("encoding", "one_bit")
        quantized = BINARY_BYTES[encoding] * dims if encoding in BINARY_BYTES else None
    elif "product" in q:
        ratio = str((q["product"] or {}).get("compression", "")).lstrip("x")
        quantized = 4.0 * dims / int(ratio) if ratio.isdigit() else None
    return int(round(original)), (int(round(quantized)) if quantized is not None else None)


def short_label(label):
    """A jingra label without top_k, which is the same for every setting of this benchmark:
    'hnsw_ef=64 oversampling=2 rescore=true top_k=10' -> 'hnsw_ef=64 oversampling=2 rescore=true'."""
    return " ".join(p for p in str(label).split() if not p.startswith("top_k="))


def summarize_rows(rows, target_recall):
    """Rows of jingra's results.csv; per build: best recall, and the fastest setting (by qps)
    that reaches the target recall."""
    by_build = {}
    for r in rows:
        by_build.setdefault(r["build"], []).append(r)
    out = []
    for name, points in by_build.items():
        best = max(points, key=lambda r: float(r["recall"]))
        meeting = [r for r in points if float(r["recall"]) >= target_recall]
        fastest = max(meeting, key=lambda r: float(r["qps"])) if meeting else None
        out.append(
            {
                "build": name,
                "best_recall": float(best["recall"]),
                "qps_at_target": float(fastest["qps"]) if fastest else None,
                "p99_at_target": float(fastest["client_ms_p99"]) if fastest else None,
                "params_at_target": short_label(fastest["label"]) if fastest else None,
                "points": len(points),
            }
        )
    return out


def golden_note(source, exact_recall):
    """One sentence on what exact (brute-force) search scored against the golden answers."""
    if exact_recall is None:
        return ""
    if source == "user":
        return (
            f"Against your own golden answers, exact search over every vector reaches recall {exact_recall:.4g}: "
            "that is the best any build can reach, so compare builds with it rather than with 1.0."
        )
    return f"Exact search over every vector matched the golden answers exactly (recall {exact_recall:.4g})."


def read_csv(path):
    with open(path, newline="") as f:
        return list(csv.DictReader(f))


def exact_recall(work):
    """Recall of the sanity check (exact search), from its own report folder."""
    path = Path(work) / "report" / "sanity" / "results.csv"
    if not path.exists():
        return None
    rows = read_csv(path)
    return float(rows[0]["recall"]) if rows else None


def _mb(n_bytes, count):
    return f"{n_bytes * count / 1e6:,.1f} MB" if n_bytes is not None else "n/a"


def summary_lines(rows, meta, exact):
    counts = meta["counts"]
    target = meta["target_recall"]
    by_name = {s["build"]: s for s in summarize_rows(rows, target)}
    k = meta["top_k"]
    lines = [
        "# Quantization experiment summary",
        "",
        f"{counts['data']:,} vectors of {meta['dims']} dimensions, {counts['queries']:,} queries, recall@{k} "
        f"against {GOLDEN_SOURCES.get(counts['golden_source'], counts['golden_source'])}. "
        f"Target recall for the speed columns: {target}.",
        "",
        golden_note(counts["golden_source"], exact),
        "",
        "| Build | Group | Original vectors (est.) | Quantized vectors (est.) | Best recall | QPS at target | p99 ms at target | Settings at target |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for b in meta["builds"]:
        s = by_name.get(b["name"])
        original, quantized = bytes_per_vector(b, meta["dims"])
        if s is None:
            lines.append(f"| {b['name']} | {b.get('group', '')} | {_mb(original, counts['data'])} | | no results | | | |")
            continue
        qps = f"{s['qps_at_target']:,.0f}" if s["qps_at_target"] is not None else "not reached"
        p99 = f"{s['p99_at_target']:.2f}" if s["p99_at_target"] is not None else ""
        lines.append(
            f"| {b['name']} | {b.get('group', '')} | {_mb(original, counts['data'])} | {_mb(quantized, counts['data'])} "
            f"| {s['best_recall']:.4f} | {qps} | {p99} | {s['params_at_target'] or ''} |"
        )
    lines += [
        "",
        "Memory columns are estimates from each method's bits per dimension, for vector storage only",
        "(no HNSW graph, payload or overhead). With quantization, Qdrant keeps the original vectors too,",
        "by default cached from disk, while the quantized copy is the part that needs to stay in RAM.",
        "Throughput is queries per second over all workers; p99 is the client-side latency.",
        "Throughput and latency come from one local run. Repeated runs of the GloVe benchmark in this",
        "repository moved individual points by 10 to 15%, so treat close numbers as equal.",
        "",
        "jingra's own CSV, summary and charts are in the jingra/ folder next to this file.",
    ]
    return lines


def main(work="/work"):
    work = Path(work)
    meta = json.loads((work / "benchmark.json").read_text())
    rows = read_csv(work / "report" / "jingra" / "results.csv")
    exact = exact_recall(work)

    lines = summary_lines(rows, meta, exact)
    out = work / "report" / "summary.md"
    out.write_text("\n".join(lines) + "\n")
    print("\n".join(lines))
    print(f"\nWrote {out}")

    # Imported here: report_html builds on this module's helpers.
    from report_html import write_report

    page = work / "report" / "report.html"
    write_report(page, rows, meta, exact)
    print(f"Wrote {page} (open it in a browser to filter and explore the results)")


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
