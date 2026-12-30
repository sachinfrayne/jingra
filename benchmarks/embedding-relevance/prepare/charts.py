"""The three charts, as SVG and PNG."""
import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
from matplotlib.text import Text
from matplotlib.transforms import Bbox

from common import KEYWORDS
from metrics import pareto

INK, MUTED, GRID = "#191919", "#666666", "#e6e6e6"
MODEL, BASELINE = "#257de0", "#f47230"
plt.rcParams.update({
    "font.size": 10, "text.color": INK, "axes.labelcolor": MUTED, "xtick.color": MUTED, "ytick.color": INK,
    "axes.edgecolor": GRID, "axes.spines.top": False, "axes.spines.right": False, "axes.grid": True,
    "grid.color": GRID, "axes.axisbelow": True, "svg.hashsalt": "jingra",
})


def color(row):
    return BASELINE if row["model"] == KEYWORDS else MODEL


def save(fig, out, name):
    for kind in ["svg", "png"]:
        fig.savefig(out / f"{name}.{kind}", dpi=160, bbox_inches="tight", metadata={"Date": None} if kind == "svg" else None)
    plt.close(fig)


def relevance(rows, out):
    fig, ax = plt.subplots(figsize=(8, 0.42 * len(rows) + 1.4))
    for y, r in enumerate(rows):
        ax.plot([r["ndcg10_low"], r["ndcg10_high"]], [y, y], color=color(r), lw=2, alpha=0.45, solid_capstyle="round")
        ax.plot(r["ndcg10"], y, "o", ms=8, color=color(r), mec="white", mew=1.5)
        ax.annotate(f"{r['ndcg10']:.3f}", (r["ndcg10_high"], y), (6, 0), textcoords="offset points", va="center", color=MUTED, fontsize=9)
    ax.set_yticks(range(len(rows)), [r["model"] for r in rows])
    ax.invert_yaxis()
    ax.grid(axis="y", visible=False)
    ax.set_xlabel("nDCG@10 against expert labels, with 95% intervals (400 questions)")
    ax.set_title("Relevance by model (BM25 keyword search in orange)", loc="left", fontsize=12)
    save(fig, out, "relevance")


def agreement(rows, out):
    """Two dots per model on one scale: how often search finds what the model thinks is closest,
    and how often it finds what people were looking for. Both are recall@10."""
    rows = [r for r in rows if r.get("agreement") is not None]
    fig, ax = plt.subplots(figsize=(8, 0.42 * len(rows) + 1.6))
    for y, r in enumerate(rows):
        ax.plot([r["recall10"], r["agreement"]], [y, y], color=GRID, lw=2, zorder=1)
        ax.plot(r["recall10"], y, "o", ms=8, color=MODEL, mec="white", mew=1.5, label="Expert labels" if y == 0 else None)
        ax.plot(r["agreement"], y, "D", ms=7, color=BASELINE, mec="white", mew=1.5, label="Brute force" if y == 0 else None)
        ax.annotate(f"{r['recall10']:.2f}", (r["recall10"], y), (-8, 0), textcoords="offset points", ha="right", va="center", color=MUTED, fontsize=9)
        ax.annotate(f"{r['agreement']:.3f}", (r["agreement"], y), (8, 0), textcoords="offset points", va="center", color=MUTED, fontsize=9)
    ax.set_yticks(range(len(rows)), [r["model"] for r in rows])
    ax.invert_yaxis()
    ax.grid(axis="y", visible=False)
    ax.set_xlim(0, 1.08)
    ax.set_xlabel("Recall@10")
    ax.set_title("The same search, scored against brute force and against experts", loc="left", fontsize=12, pad=26)
    ax.legend(loc="lower left", bbox_to_anchor=(0, 1), ncols=2, frameon=False, borderaxespad=0)
    save(fig, out, "relevance_vs_agreement")


def label(fig, ax, points, line, names):
    """Puts each name at the nearest free spot: clear of the dots, the line and the other names.
    A thin line ties a name to its dot when it had to move away."""
    fig.canvas.draw()
    at = ax.transData.transform(points)
    path = ax.transData.transform(line)
    taken = [Bbox.from_bounds(x - 9, y - 9, 18, 18) for x, y in at]
    for a, b in zip(path, path[1:]):
        taken += [Bbox.from_bounds(*(a + (b - a) * t - 3), 6, 6) for t in np.linspace(0, 1, 80)]
    spots = [(r * np.cos(t), r * np.sin(t)) for r in range(10, 150, 6) for t in np.linspace(0, 2 * np.pi, 24, endpoint=False)]
    for (x, y), (name, ink) in zip(points, names):
        for dx, dy in spots:
            side = "left" if dx > 3 else "right" if dx < -3 else "center"
            t = ax.annotate(name, (x, y), (dx, dy), textcoords="offset points", ha=side, va="center", fontsize=8.5, color=ink,
                            arrowprops={"arrowstyle": "-", "color": "#bbbbbb", "lw": 0.7, "shrinkB": 5} if np.hypot(dx, dy) > 16 else None)
            t.update_positions(fig.canvas.get_renderer())
            box = Text.get_window_extent(t).padded(2)
            if ax.bbox.contains(box.x0, box.y0) and ax.bbox.contains(box.x1, box.y1) and not box.count_overlaps(taken):
                taken.append(box)
                break
            t.remove()
        else:
            raise RuntimeError(f"no free spot for the label {name}")


def cost(rows, out):
    """Local models only: a hosted model's time is mostly network and limits."""
    rows = sorted((r for r in rows if r.get("embed_ms_per_article") and r.get("source") != "hosted"), key=lambda r: r["embed_ms_per_article"])
    points = [(r["embed_ms_per_article"], r["ndcg10"]) for r in rows]
    best = pareto(points)
    fig, ax = plt.subplots(figsize=(9, 5.6))
    line = [p for p, b in zip(points, best) if b]
    ax.plot(*zip(*line), color=MODEL, lw=2, zorder=1)
    for (x, y), b in zip(points, best):
        ax.plot(x, y, "o", ms=8, color=MODEL if b else "#a7cbf3", mec="white", mew=1.5)
    ax.set_xscale("log")
    ax.margins(x=0.12, y=0.12)
    ax.set_xlabel("Milliseconds to embed one article on this machine (log scale)")
    ax.set_ylabel("nDCG@10 against expert labels")
    ax.set_title("Relevance against embedding time, with the Pareto frontier", loc="left", fontsize=12)
    label(fig, ax, points, line, [(r["model"], INK if b else MUTED) for r, b in zip(rows, best)])
    save(fig, out, "relevance_vs_time")


def write(rows, out):
    relevance(rows, out)
    agreement(rows, out)
    if any(r.get("embed_ms_per_article") and r.get("source") != "hosted" for r in rows):
        cost(rows, out)
