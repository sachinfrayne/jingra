"""Writes report/report.html: one self-contained, interactive page of the results.

Open it in any browser, offline. Tick variants or whole families on or off, switch between
throughput and latency, zoom into the high-recall end, and hover a point to see the exact
settings behind it. The data is embedded in the page and drawn with a little plain
JavaScript, so the file can be emailed or attached on its own.
"""

import json

from generate_configs import GROUP_TITLES
from summarize import bytes_per_vector, golden_note, summarize_rows

METRICS = (("throughput", "qps", True), ("latency_p99", "p99", False), ("latency_median", "p50", False))
TITLES = {"baseline": "Baseline", "other": "Other", **GROUP_TITLES}


def frontier_flags(points, higher_is_better):
    """For (recall, value) points, whether each is on the Pareto frontier: no other point has
    recall at least as high and a better-or-equal value. Same rule as jingra's charts."""
    order = sorted(
        range(len(points)),
        key=lambda i: (-points[i][0], -points[i][1] if higher_is_better else points[i][1], i),
    )
    flags = [False] * len(points)
    best = None
    for i in order:
        value = points[i][1]
        if best is None or (value > best if higher_is_better else value < best):
            flags[i] = True
            best = value
    return flags


def parse_param_key(key):
    """'hnsw_ef=32_oversampling=2.0_size=10' -> {'hnsw_ef': '32', 'oversampling': '2.0', 'size': '10'}.
    Parameter names can contain underscores, so a piece without '=' joins the next piece."""
    params, pending = {}, ""
    for piece in key.split("_"):
        if "=" not in piece:
            pending += piece + "_"
            continue
        name, _, value = (pending + piece).partition("=")
        params[name] = value
        pending = ""
    return params


def build_report_data(rows, meta, counts, exact_recall=None):
    by_variant = {}
    for r in rows:
        by_variant.setdefault(r["dataset_name"], []).append(r)

    variants = []
    for v in meta["variants"]:
        measured = by_variant.get(v["name"])
        if not measured:
            continue
        points = [
            {
                "recall": float(r["recall"]),
                "qps": float(r["throughput"]),
                "p99": float(r["latency_p99"]),
                "p50": float(r["latency_median"]),
                "params": parse_param_key(r["param_key"]),
                "frontier": {},
            }
            for r in measured
        ]
        for metric, key, higher in METRICS:
            for point, flag in zip(points, frontier_flags([(p["recall"], p[key]) for p in points], higher)):
                point["frontier"][metric] = flag
        group = v.get("group") or "other"
        variants.append({"name": v["name"], "group": group, "group_title": TITLES.get(group, group), "points": points})

    stats = {s["variant"]: s for s in summarize_rows(rows, meta["target_recall"])}
    summary = []
    for v in meta["variants"]:
        original, quantized = bytes_per_vector(v, meta["dims"])
        s = stats.get(v["name"], {})
        summary.append(
            {
                "variant": v["name"],
                "group_title": TITLES.get(v.get("group") or "other", v.get("group")),
                "original_mb": original * counts["data"] / 1e6,
                "quantized_mb": quantized * counts["data"] / 1e6 if quantized is not None else None,
                "best_recall": s.get("best_recall"),
                "qps_at_target": s.get("qps_at_target"),
                "p99_at_target": s.get("p99_at_target"),
                "params_at_target": s.get("params_at_target"),
            }
        )

    return {
        "dims": meta["dims"],
        "top_k": meta["top_k"],
        "target_recall": meta["target_recall"],
        "counts": counts,
        "golden_note": golden_note(counts.get("golden_source"), exact_recall),
        "variants": variants,
        "summary": summary,
    }


def render_html(data):
    # Escaping every "<" keeps the JSON valid and makes it impossible for any text in the data
    # to close the script element early.
    payload = json.dumps(data).replace("<", "\\u003c")
    return PAGE.replace("__REPORT_DATA__", payload)


def write_report(path, rows, meta, counts, exact_recall=None):
    path.write_text(render_html(build_report_data(rows, meta, counts, exact_recall)))


PAGE = r"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Quantization benchmark results</title>
<style>
  :root { --text: #1a1a1a; --muted: #666; --line: #e3e3e3; --panel: #f6f6f6; --accent: #1f4fd1; }
  * { box-sizing: border-box; }
  body { margin: 0; font: 14px/1.45 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; color: var(--text); background: #fff; }
  header { padding: 20px 24px 8px; }
  h1 { font-size: 20px; margin: 0 0 4px; }
  h2 { font-size: 16px; margin: 28px 0 8px; }
  .facts, .note { color: var(--muted); margin: 2px 0; }
  .controls { display: flex; flex-wrap: wrap; gap: 18px; align-items: center; padding: 8px 24px 12px; border-bottom: 1px solid var(--line); }
  .controls label { display: flex; align-items: center; gap: 6px; }
  main { display: flex; gap: 16px; padding: 16px 24px; align-items: flex-start; }
  aside { width: 250px; flex: none; background: var(--panel); border-radius: 8px; padding: 12px; max-height: 560px; overflow: auto; }
  .bulk { display: flex; gap: 6px; margin-bottom: 8px; }
  button { font: inherit; font-size: 12px; padding: 3px 8px; border: 1px solid #ccc; background: #fff; border-radius: 4px; cursor: pointer; }
  button:hover { border-color: var(--accent); color: var(--accent); }
  .group { margin: 10px 0 4px; }
  .group-head { display: flex; align-items: center; gap: 6px; font-weight: 600; }
  .group-head .only { margin-left: auto; font-weight: 400; }
  .variant { display: flex; align-items: center; gap: 6px; padding: 2px 0 2px 18px; cursor: pointer; }
  .swatch { width: 14px; height: 4px; border-radius: 2px; flex: none; }
  #chart-wrap { flex: 1; width: 100%; min-width: 0; position: relative; }
  svg { display: block; width: 100%; height: 560px; }
  .axis-label { font-size: 13px; fill: var(--text); }
  .tick { font-size: 12px; fill: var(--muted); }
  #tooltip { position: absolute; pointer-events: none; background: #fff; border: 1px solid #bbb; border-radius: 6px; padding: 8px 10px; font-size: 12px; box-shadow: 0 2px 8px rgba(0,0,0,.12); display: none; white-space: nowrap; }
  #tooltip b { font-size: 13px; }
  section { padding: 0 24px 32px; }
  .table-wrap { overflow-x: auto; }
  table { border-collapse: collapse; width: 100%; font-size: 13px; }
  th, td { text-align: left; padding: 5px 8px; border-bottom: 1px solid var(--line); }
  th { background: var(--panel); font-weight: 600; }
  td.num { text-align: right; font-variant-numeric: tabular-nums; }
  td:first-child { white-space: nowrap; }
  @media (max-width: 800px) { main { flex-direction: column; } aside { width: 100%; max-height: none; } }
</style>
</head>
<body>
<header>
  <h1>Quantization benchmark results</h1>
  <p class="facts" id="facts"></p>
  <p class="note" id="golden-note"></p>
</header>
<div class="controls">
  <label>Chart
    <select id="metric">
      <option value="throughput">Recall vs throughput</option>
      <option value="latency_p99">Recall vs p99 latency</option>
      <option value="latency_median">Recall vs median latency</option>
    </select>
  </label>
  <label>Recall from <input type="range" id="min-recall" min="0" max="0.99" step="0.01"> <span id="min-recall-value"></span></label>
  <label><input type="checkbox" id="show-all" checked> Show every measured point</label>
</div>
<main>
  <aside>
    <div class="bulk"><button id="all">Show all</button><button id="none">Hide all</button></div>
    <div id="variants"></div>
  </aside>
  <div id="chart-wrap">
    <svg id="chart" role="img" aria-label="Recall against the selected metric for the selected variants"></svg>
    <div id="tooltip"></div>
  </div>
</main>
<section>
  <h2>Summary</h2>
  <p class="note" id="summary-note"></p>
  <div class="table-wrap"><table id="summary"></table></div>
  <p class="note">Memory figures are estimates from each method's bits per dimension, for vector storage only. With quantization, Qdrant also keeps the original vectors, by default cached from disk; the quantized copy is the part that has to stay in RAM. Results come from one run on one machine, so treat close numbers as equal.</p>
</section>
<script type="application/json" id="report-data">__REPORT_DATA__</script>
<script>
(function () {
  "use strict";
  var DATA = JSON.parse(document.getElementById("report-data").textContent);
  var SVG = "http://www.w3.org/2000/svg";
  var PALETTE = ["#1f77b4", "#d62728", "#2ca02c", "#ff7f0e", "#9467bd", "#17becf", "#8c564b",
    "#e377c2", "#bcbd22", "#7f7f7f", "#003f7a", "#800026", "#006400", "#a65600", "#54278f", "#5f9ea0"];
  var METRICS = {
    throughput: { key: "qps", label: "Throughput (queries per second)", higher: true, log: true },
    latency_p99: { key: "p99", label: "p99 latency (ms)", higher: false, log: false },
    latency_median: { key: "p50", label: "Median latency (ms)", higher: false, log: false }
  };

  var colors = {};
  var next = 0;
  DATA.variants.forEach(function (v) {
    colors[v.name] = v.group === "baseline" ? "#111111" : PALETTE[next++ % PALETTE.length];
  });

  var state = { metric: "throughput", minRecall: defaultMinRecall(), showAll: true, hidden: {} };

  function defaultMinRecall() {
    var lowest = 1;
    DATA.variants.forEach(function (v) {
      v.points.forEach(function (p) { if (p.frontier.throughput) lowest = Math.min(lowest, p.recall); });
    });
    return Math.max(0, Math.floor(lowest * 20) / 20);
  }

  function el(tag, attrs, text) {
    var node = document.createElementNS(SVG, tag);
    for (var k in attrs) node.setAttribute(k, attrs[k]);
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function fmt(n, digits) {
    return n.toLocaleString("en-US", { minimumFractionDigits: digits || 0, maximumFractionDigits: digits || 0 });
  }

  function tickLabel(v) {
    if (v >= 1000) return fmt(v);
    if (v >= 1) return String(Number(v.toPrecision(3)));
    return String(Number(v.toPrecision(2)));
  }

  // Log-axis ticks at 1, 2, 3, 5 and 7 of every decade, as in jingra's SVG charts.
  function logTicks(lo, hi) {
    var ticks = [];
    for (var e = Math.floor(Math.log10(lo)); Math.pow(10, e) <= hi; e++) {
      [1, 2, 3, 5, 7].forEach(function (s) {
        var t = e >= 0 ? s * Math.pow(10, e) : s / Math.pow(10, -e);
        if (t >= lo && t <= hi) ticks.push(t);
      });
    }
    return ticks;
  }

  function nextLogTick(v) {
    var t = logTicks(v, v * 10);
    return t.length ? t[0] : v;
  }

  function linearTicks(hi) {
    var raw = hi / 5;
    var mag = Math.pow(10, Math.floor(Math.log10(raw)));
    var step = [1, 2, 2.5, 5, 10].map(function (m) { return m * mag; }).find(function (s) { return s >= raw; });
    var ticks = [];
    for (var t = 0; t <= hi + 1e-9; t += step) ticks.push(Number(t.toPrecision(6)));
    return { ticks: ticks, hi: ticks[ticks.length - 1] };
  }

  function buildSidebar() {
    var box = document.getElementById("variants");
    box.textContent = "";
    var groups = [];
    DATA.variants.forEach(function (v) {
      if (groups.indexOf(v.group) < 0) groups.push(v.group);
    });
    groups.forEach(function (g) {
      var members = DATA.variants.filter(function (v) { return v.group === g; });
      var wrap = document.createElement("div");
      wrap.className = "group";
      var head = document.createElement("label");
      head.className = "group-head";
      var groupBox = document.createElement("input");
      groupBox.type = "checkbox";
      var shown = members.filter(function (v) { return !state.hidden[v.name]; }).length;
      groupBox.checked = shown === members.length;
      groupBox.indeterminate = shown > 0 && shown < members.length;
      groupBox.addEventListener("change", function () {
        members.forEach(function (v) { state.hidden[v.name] = !groupBox.checked; });
        refresh();
      });
      head.appendChild(groupBox);
      head.appendChild(document.createTextNode(members[0].group_title));
      if (g !== "baseline") {
        var only = document.createElement("button");
        only.className = "only";
        only.textContent = "only";
        only.title = "Show only this family and the baseline";
        only.addEventListener("click", function (e) {
          e.preventDefault();
          DATA.variants.forEach(function (v) { state.hidden[v.name] = !(v.group === g || v.group === "baseline"); });
          refresh();
        });
        head.appendChild(only);
      }
      wrap.appendChild(head);
      members.forEach(function (v) {
        var row = document.createElement("label");
        row.className = "variant";
        var cb = document.createElement("input");
        cb.type = "checkbox";
        cb.checked = !state.hidden[v.name];
        cb.addEventListener("change", function () { state.hidden[v.name] = !cb.checked; refresh(); });
        var sw = document.createElement("span");
        sw.className = "swatch";
        sw.style.background = colors[v.name];
        row.appendChild(cb);
        row.appendChild(sw);
        row.appendChild(document.createTextNode(v.name));
        wrap.appendChild(row);
      });
      box.appendChild(wrap);
    });
  }

  function draw() {
    var svg = document.getElementById("chart");
    svg.textContent = "";
    // A redraw replaces the dot under the mouse, so its "mouse left" event never fires.
    document.getElementById("tooltip").style.display = "none";
    var metric = METRICS[state.metric];
    // Width comes from the container, which is what the page lays out, not from the SVG. The
    // viewBox keeps the drawing in proportion if the container changes before the next redraw.
    var W = document.getElementById("chart-wrap").clientWidth || 900, H = 560;
    svg.setAttribute("viewBox", "0 0 " + W + " " + H);
    lastDrawnWidth = W;
    var m = { l: 78, r: 18, t: 16, b: 52 };
    var visible = DATA.variants.filter(function (v) { return !state.hidden[v.name]; });
    var inRange = function (p) { return p.recall >= state.minRecall; };
    var values = [];
    visible.forEach(function (v) {
      v.points.filter(inRange).forEach(function (p) { if (p[metric.key] > 0) values.push(p[metric.key]); });
    });
    if (!values.length) {
      svg.appendChild(el("text", { x: W / 2, y: H / 2, "text-anchor": "middle", class: "axis-label" },
        "Nothing to show: select a variant, or lower the recall range."));
      return;
    }

    var x0 = state.minRecall, x1 = 1.0, xPad = (x1 - x0) * 0.02;
    var sx = function (r) { return m.l + (r - x0 + xPad) / (x1 - x0 + 2 * xPad) * (W - m.l - m.r); };
    var yTicks, sy, lo, hi;
    if (metric.log) {
      lo = Math.min.apply(null, values) * 0.8;
      hi = nextLogTick(Math.max.apply(null, values) * 1.02);
      yTicks = logTicks(lo, hi);
      sy = function (v) { return H - m.b - (Math.log(v) - Math.log(lo)) / (Math.log(hi) - Math.log(lo)) * (H - m.t - m.b); };
    } else {
      var lt = linearTicks(Math.max.apply(null, values) * 1.05);
      lo = 0; hi = lt.hi; yTicks = lt.ticks;
      sy = function (v) { return H - m.b - (v - lo) / (hi - lo) * (H - m.t - m.b); };
    }

    yTicks.forEach(function (t) {
      svg.appendChild(el("line", { x1: m.l, x2: W - m.r, y1: sy(t), y2: sy(t), stroke: "#eee" }));
      svg.appendChild(el("text", { x: m.l - 8, y: sy(t) + 4, "text-anchor": "end", class: "tick" }, tickLabel(t)));
    });
    var span = x1 - x0;
    var step = [0.01, 0.02, 0.05, 0.1].find(function (s) { return span / s <= 10; }) || 0.1;
    for (var r = Math.ceil(x0 / step - 1e-9) * step; r <= x1 + 1e-9; r += step) {
      svg.appendChild(el("line", { x1: sx(r), x2: sx(r), y1: m.t, y2: H - m.b, stroke: "#f2f2f2" }));
      svg.appendChild(el("text", { x: sx(r), y: H - m.b + 18, "text-anchor": "middle", class: "tick" }, r.toFixed(2)));
    }
    svg.appendChild(el("line", { x1: m.l, x2: m.l, y1: m.t, y2: H - m.b, stroke: "#999" }));
    svg.appendChild(el("line", { x1: m.l, x2: W - m.r, y1: H - m.b, y2: H - m.b, stroke: "#999" }));
    svg.appendChild(el("text", { x: (m.l + W - m.r) / 2, y: H - 12, "text-anchor": "middle", class: "axis-label" },
      "Recall@" + DATA.top_k + " (higher is better)"));
    svg.appendChild(el("text", { x: 18, y: (m.t + H - m.b) / 2, "text-anchor": "middle", class: "axis-label",
      transform: "rotate(-90 18 " + (m.t + H - m.b) / 2 + ")" },
      metric.label + (metric.higher ? " (higher is better)" : " (lower is better)")));

    var tooltip = document.getElementById("tooltip");
    function point(v, p, radius, opacity) {
      var c = el("circle", { cx: sx(p.recall), cy: sy(p[metric.key]), r: radius, fill: colors[v.name], "fill-opacity": opacity });
      c.addEventListener("mouseenter", function (e) { showTooltip(e, v, p); c.setAttribute("r", radius + 2); });
      c.addEventListener("mouseleave", function () { tooltip.style.display = "none"; c.setAttribute("r", radius); });
      svg.appendChild(c);
    }

    visible.forEach(function (v) {
      var pts = v.points.filter(function (p) { return inRange(p) && p[metric.key] > 0; });
      var front = pts.filter(function (p) { return p.frontier[state.metric]; })
        .sort(function (a, b) { return a.recall - b.recall; });
      if (state.showAll) pts.filter(function (p) { return !p.frontier[state.metric]; }).forEach(function (p) { point(v, p, 3, 0.3); });
      if (front.length > 1) {
        svg.appendChild(el("polyline", {
          points: front.map(function (p) { return sx(p.recall) + "," + sy(p[metric.key]); }).join(" "),
          fill: "none", stroke: colors[v.name], "stroke-width": 2
        }));
      }
      front.forEach(function (p) { point(v, p, 4.5, 1); });
    });
  }

  function showTooltip(e, v, p) {
    var tip = document.getElementById("tooltip");
    tip.textContent = "";
    var title = document.createElement("b");
    title.textContent = v.name;
    tip.appendChild(title);
    var lines = [
      "Recall@" + DATA.top_k + ": " + p.recall.toFixed(4),
      "Throughput: " + fmt(p.qps) + " queries/s",
      "Latency: p99 " + p.p99.toFixed(2) + " ms, median " + p.p50.toFixed(2) + " ms"
    ];
    Object.keys(p.params).forEach(function (k) { if (k !== "size") lines.push(k + " = " + p.params[k]); });
    lines.forEach(function (text) {
      var d = document.createElement("div");
      d.textContent = text;
      tip.appendChild(d);
    });
    var wrap = document.getElementById("chart-wrap").getBoundingClientRect();
    tip.style.display = "block";
    var left = e.clientX - wrap.left + 14;
    if (left + tip.offsetWidth > wrap.width) left = e.clientX - wrap.left - tip.offsetWidth - 14;
    tip.style.left = left + "px";
    tip.style.top = (e.clientY - wrap.top + 10) + "px";
  }

  function buildSummary() {
    var c = DATA.counts;
    document.getElementById("facts").textContent = fmt(c.data) + " vectors of " + DATA.dims + " dimensions, " +
      fmt(c.queries) + " queries, recall@" + DATA.top_k + ".";
    document.getElementById("golden-note").textContent = DATA.golden_note;
    document.getElementById("summary-note").textContent = "The speed columns show the fastest setting that reaches recall " +
      DATA.target_recall + ".";
    var table = document.getElementById("summary");
    var head = ["Variant", "Family", "Original vectors (est.)", "Quantized vectors (est.)", "Best recall",
      "QPS at target", "p99 ms at target", "Settings at target"];
    var tr = document.createElement("tr");
    head.forEach(function (h) { var th = document.createElement("th"); th.textContent = h; tr.appendChild(th); });
    table.appendChild(tr);
    DATA.summary.forEach(function (s) {
      var row = document.createElement("tr");
      var cells = [
        [s.variant, false],
        [s.group_title || "", false],
        [fmt(s.original_mb, 1) + " MB", true],
        [s.quantized_mb === null ? "n/a" : fmt(s.quantized_mb, 1) + " MB", true],
        [s.best_recall === null || s.best_recall === undefined ? "no results" : s.best_recall.toFixed(4), true],
        [s.qps_at_target ? fmt(s.qps_at_target) : "not reached", true],
        [s.p99_at_target ? s.p99_at_target.toFixed(2) : "", true],
        [s.params_at_target ? s.params_at_target.replace(/_size=\d+$/, "") : "", false]
      ];
      cells.forEach(function (cell, i) {
        var td = document.createElement("td");
        td.textContent = cell[0];
        if (cell[1]) td.className = "num";
        if (i === 0 && colors[s.variant]) {
          var sw = document.createElement("span");
          sw.className = "swatch";
          sw.style.cssText = "display:inline-block;margin-right:6px;vertical-align:middle;background:" + colors[s.variant];
          td.insertBefore(sw, td.firstChild);
        }
        row.appendChild(td);
      });
      table.appendChild(row);
    });
  }

  function refresh() { buildSidebar(); draw(); }

  var slider = document.getElementById("min-recall");
  slider.value = state.minRecall;
  document.getElementById("min-recall-value").textContent = state.minRecall.toFixed(2);
  slider.addEventListener("input", function () {
    state.minRecall = Number(slider.value);
    document.getElementById("min-recall-value").textContent = state.minRecall.toFixed(2);
    draw();
  });
  document.getElementById("metric").addEventListener("change", function (e) { state.metric = e.target.value; draw(); });
  document.getElementById("show-all").addEventListener("change", function (e) { state.showAll = e.target.checked; draw(); });
  document.getElementById("all").addEventListener("click", function () { state.hidden = {}; refresh(); });
  document.getElementById("none").addEventListener("click", function () {
    DATA.variants.forEach(function (v) { state.hidden[v.name] = true; });
    refresh();
  });
  // Redraw whenever the chart's container changes width: a window resize, or the page switching
  // between the side-by-side and stacked layouts. Redraws only when the width actually changed.
  var lastDrawnWidth = -1;
  var wrap = document.getElementById("chart-wrap");
  function onContainerResize(width) {
    if (Math.abs(width - lastDrawnWidth) >= 1) draw();
  }
  if (window.ResizeObserver) {
    new ResizeObserver(function (entries) {
      onContainerResize(entries[entries.length - 1].contentRect.width);
    }).observe(wrap);
  } else {
    window.addEventListener("resize", function () { onContainerResize(wrap.clientWidth); });
  }

  buildSummary();
  refresh();
})();
</script>
</body>
</html>
"""
