#!/usr/bin/env python3
"""report.py RAW...: tables from the raw data of bench.py. RAW is a folder or .jsonl files.

An interval comes from a bootstrap over repeats: each of 2,000 rounds draws whole repeats with replacement, the same ones for
both programs, and takes the 2.5th and the 97.5th percentile of what comes out."""

import argparse
import json
import random
import sys
from collections import defaultdict
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ROUNDS = 2000
FEWEST_REPEATS = 5

Record = dict[str, Any]
# The samples of each repeat.
Samples = dict[int, list[float]]
Statistic = Callable[[list[float]], float]


def percentile(values: Iterable[float], p: float) -> float:
    """With linear interpolation between the two nearest values, as numpy does it."""
    ordered = sorted(values)
    at = (len(ordered) - 1) * p / 100
    low = int(at)
    high = min(low + 1, len(ordered) - 1)
    return ordered[low] + (ordered[high] - ordered[low]) * (at - low)


def median(values: Iterable[float]) -> float:
    return percentile(values, 50)


def slope(values: list[float]) -> float:
    """Least squares, per step."""
    n = len(values)
    mean_x, mean_y = (n - 1) / 2, sum(values) / n
    return sum((x - mean_x) * (y - mean_y) for x, y in enumerate(values)) / sum((x - mean_x) ** 2 for x in range(n))


def pooled(samples: Samples, repeats: Iterable[int]) -> list[float]:
    return [value for repeat in repeats for value in samples[repeat]]


@dataclass(frozen=True)
class Estimate:
    value: float
    low: float
    high: float
    repeats: int


def estimate(samples: Samples, statistic: Statistic, base: Samples | None = None) -> Estimate:
    """A statistic of one program, or how many times that of `base` it is, over the repeats that both have."""
    repeats = sorted(samples if base is None else samples.keys() & base.keys())
    if not repeats:
        return Estimate(float("nan"), float("nan"), float("nan"), 0)

    def of(chosen: list[int]) -> float:
        value = statistic(pooled(samples, chosen))
        if base is None:
            return value
        other = statistic(pooled(base, chosen))
        return value / other if other else float("inf") if value else 1.0

    draw = random.Random(1)
    rounds = [of(draw.choices(repeats, k=len(repeats))) for _ in range(ROUNDS)]
    return Estimate(of(repeats), percentile(rounds, 2.5), percentile(rounds, 97.5), len(repeats))


def verdict(found: Estimate, limit: float) -> str:
    """Pass or fail only if the whole interval is on one side of the limit."""
    if found.repeats < FEWEST_REPEATS:
        return "unknown"
    return "pass" if found.high <= limit else "fail" if found.low > limit else "unknown"


def measures(record: Record) -> dict[str, list[float]]:
    """The figures in one valid record."""
    part, data = record["part"], record["data"]
    if part == "idle":
        window, seconds = data["window"], data["window"]["wall_ns"] / 1e9
        found = {
            "CPU, % of a core": window["cpu_ns"] / seconds / 1e7,
            "switches/s, voluntary": window["voluntary"] / seconds,
            "switches/s, involuntary": window["involuntary"] / seconds,
            "warm-up CPU, ms": data["warm_up"]["cpu_until_rest_ns"] / 1e6,
            "warm-up until rest, s": data["warm_up"]["rested_after_ns"] / 1e9,
        }
        found |= {f"{name.upper()}, MiB": kib / 1024 for name, kib in data["memory_kib"].items()}
    elif part.startswith("nav-") or part in ("browse", "edges"):
        window = data["window"]
        cpu = window["cpu_ns"] / 1e6 + window["children_cpu_ms"]
        found = {
            "CPU, ms/key": cpu / data["keys"],
            "CPU while typing, % of a core": cpu / (data["typed_ns"] / 1e6) * 100,
            "switches/key": (window["voluntary"] + window["involuntary"]) / data["keys"],
            "compositor CPU, ms/key": window["compositor_cpu_ns"] / 1e6 / data["keys"],
        }
    elif part in ("latency", "validate"):
        found_at = [s["list"] for s in data["samples"] if s["list"]]
        found = {
            "visible, ms": [at["read"] for at in found_at],
            "handed to the compositor's output, ms": [at["committed"] for at in found_at],
        }
    elif part in ("startup", "chooser"):
        found = {"listing drawn, ms": data["listing"]["read"], "first key acted on, ms": data["acted"]["read"]}
    elif part == "previews":
        found = {"finished, ms": data["finished"]["read"]}
    elif part == "memory":
        pss = [m["pss"] / 1024 for m in data["memory_kib"]]
        half = pss[len(pss) // 2 :]
        found = {
            "PSS slope, MiB/round, 2nd half": slope(half),
            "PSS after the last round, MiB": pss[-1],
            "PSS growth in all, MiB": pss[-1] - pss[0],
        }
    else:
        raise ValueError(f"unknown part {part}")
    return {name: value if isinstance(value, list) else [value] for name, value in found.items()}


Key = tuple[str, str, str, str]  # part, case, measure, label


def collect(records: list[Record]) -> dict[Key, Samples]:
    table: dict[Key, Samples] = defaultdict(lambda: defaultdict(list))
    for record in records:
        if not record["valid"]:
            continue
        case = "start" if record["part"] == "startup" else record["case"]
        for name, values in measures(record).items():
            table[record["part"], case, name, record["binary"]["label"]][record["repeat"]] += values
    return table


def number(value: float) -> str:
    return "-" if value != value else f"{value:.0f}" if abs(value) >= 1000 else f"{value:.3g}"


def grid(header: list[str], rows: list[list[str]]) -> str:
    widths = [max(len(row[i]) for row in [header, *rows]) for i in range(len(header))]
    line = lambda row: "| " + " | ".join(cell.ljust(width) for cell, width in zip(row, widths)) + " |"
    return "\n".join([line(header), "|" + "|".join("-" * (w + 2) for w in widths) + "|", *map(line, rows)])


def figures(table: dict[Key, Samples], reference: str) -> str:
    rows = []
    for (part, case, name, label), samples in table.items():
        values = pooled(samples, samples)
        ratio = "-"
        base = table.get((part, case, name, reference))
        if label != reference and base:
            found = estimate(samples, median, base)
            ratio = f"{number(found.value)} [{number(found.low)}, {number(found.high)}]"
        spread = f"{number(percentile(values, 25))} to {number(percentile(values, 75))}"
        extremes = f"{number(min(values))} to {number(max(values))}"
        rows.append([part, case, name, label, f"{len(samples)}/{len(values)}", number(median(values)), spread, extremes, ratio])
    rows.sort(key=lambda r: r[:3])
    return grid(
        [
            "part",
            "case",
            "measure",
            "program",
            "repeats/samples",
            "median",
            "middle half",
            "min to max",
            f"times {reference} [95%]",
        ],
        rows,
    )


def percentiles(table: dict[Key, Samples]) -> str:
    rows = []
    for (part, _case, name, label), samples in table.items():
        if part == "latency":
            cells = [estimate(samples, lambda v, p=p: percentile(v, p)) for p in (50, 95, 99)]
            rows.append(
                [
                    name,
                    label,
                    str(len(pooled(samples, samples))),
                    *(f"{number(c.value)} [{number(c.low)}, {number(c.high)}]" for c in cells),
                ]
            )
    return grid(["one key to its row", "program", "samples", "p50 [95%]", "p95 [95%]", "p99 [95%]"], rows)


def delays(table: dict[Key, Samples]) -> str:
    """How much later the median picture came with a delay of known length than without."""
    rows = []
    for (part, case, name, label), samples in table.items():
        kind, _, added = case.partition("-")
        without = table.get((part, f"{kind}-0", name, label))
        if part == "validate" and name == "visible, ms" and added != "0" and without:
            cost, slow = median(pooled(without, without)), median(pooled(samples, samples))
            what = "test program" if kind == "control" else f"{label}, held"
            rows.append([what, label, added, number(slow - cost), number(cost)])
    return (
        grid(["what", "repeats of", "ms added", "ms seen", "ms without"], rows)
        if rows
        else "Not checked: the validate part is not in this data."
    )


def goals(table: dict[Key, Samples], label: str, reference: str, before: str) -> list[list[str]]:
    """Each goal with what was found. A goal without data stays in the table as unknown."""
    rows: list[list[str]] = []

    def judge(goal: str, limit: float, key: tuple[str, str, str], statistic: Statistic = median, base: str | None = None) -> None:
        samples = table.get((*key, label))
        other = table.get((*key, base)) if base else None
        if not samples or (base and not other):
            rows.append([label, goal, "-", number(limit), "unknown"])
            return
        found = estimate(samples, statistic, other)
        rows.append(
            [
                label,
                goal,
                f"{number(found.value)} [{number(found.low)}, {number(found.high)}]",
                number(limit),
                verdict(found, limit),
            ]
        )

    judge("steady idle CPU, % of a core", 0.5, ("idle", "idle", "CPU, % of a core"))
    judge("idle PSS, MiB (preferred)", 150, ("idle", "idle", "PSS, MiB"))
    for folder in ("small", "medium", "large"):
        for rate in ("repeat", "fast"):
            for preview in ("preview", "plain"):
                case = f"{folder}-{rate}-{preview}"
                judge(f"CPU per key, times {reference}: {case}", 2, (f"nav-{folder}", case, "CPU, ms/key"), base=reference)
    judge(f"CPU per key, times {reference}: browse", 2, ("browse", "browse", "CPU, ms/key"), base=reference)
    if label != before:
        for case in ("top-preview", "bottom-preview", "top-plain", "bottom-plain"):
            judge(f"CPU at an edge, times {before}: {case}", 0.2, ("edges", case, "CPU, ms/key"), base=before)
    for p, limit in ((95, 16), (99, 33)):
        judge(f"key to visible, p{p}, ms", limit, ("latency", "key-to-list", "visible, ms"), lambda v, p=p: percentile(v, p))
    judge(f"start until a key works, times {reference}", 1.25, ("startup", "start", "first key acted on, ms"), base=reference)
    for kind in ("png", "jpeg", "webp", "pdf", "source", "archive"):
        judge(f"preview, times {reference}: {kind}", 1, ("previews", kind, "finished, ms"), base=reference)
    judge("memory growth, MiB/round", 0.1, ("memory", "rounds", "PSS slope, MiB/round, 2nd half"))
    for case in ("running", "on-demand"):
        judge(
            f"file chooser until a key works, times {reference}: {case}",
            1.25,
            ("chooser", case, "first key acted on, ms"),
            base=reference,
        )
    return rows


def conditions(records: list[Record], quiet_load: float) -> str:
    loads = [load for r in records for load in (r["load_before"][0], r["load_after"][0])]
    lines = []
    if max(loads) > quiet_load:
        lines.append(f"PRELIMINARY: the machine was busy (load up to {max(loads):.1f}; {quiet_load:g} counts as quiet).")
    lines.append("One desktop (sietch) only. Performance on a laptop is unmeasured.")
    lines.append(
        f"Load, 1 minute: {min(loads):.1f} to {max(loads):.1f}, median {median(loads):.1f}. Time: {records[0]['time']} to {records[-1]['time']}."
    )
    machine = records[0]["machine"]
    lines.append(
        f"{machine['cpu']}, {machine['cpus']} threads, governor {'/'.join(machine['governor'])}, Linux {machine['kernel']}."
    )
    outputs = sorted(
        {
            f"{r['output']['width']}x{r['output']['height']} at {r['output']['refresh_hz']:g} Hz, scale {r['output']['scale']:g}"
            for r in records
        }
    )
    lines.append(f"Output: {'; '.join(outputs)}. Compositor draws with {records[0]['output']['compositor_draws_with']}.")
    lines.append(
        f"Config: {', '.join(sorted({r['config_sha256'][:12] for r in records}))}. Renderer allowed: {', '.join(sorted({r['renderer_requested'] for r in records}))}."
    )
    for label in sorted({r["binary"]["label"] for r in records}):
        own = [r for r in records if r["binary"]["label"] == label]
        for store in sorted({(r["binary"]["store_path"], r["binary"]["commit"]) for r in own}):
            lines.append(f"{label}: {store[0]}, commit {store[1]}")
        drew: dict[str, set[str]] = defaultdict(set)
        for r in own:
            if r["backend"] and not r["case"].startswith("control"):
                drew[r["backend"]["used"]].add(r["part"])
        lines += [f"  drew with {used}: {', '.join(sorted(where))}" for used, where in sorted(drew.items())]
    return "\n".join(lines)


def invalid(records: list[Record]) -> str:
    bad = [r for r in records if not r["valid"]]
    rows = [[r["part"], r["case"], r["binary"]["label"], str(r["repeat"]), "; ".join(r["problems"])] for r in bad]
    return f"{len(bad)} of {len(records)} results are invalid and in no figure.\n" + (
        grid(["part", "case", "program", "repeat", "why"], rows) if rows else ""
    )


def notes(records: list[Record]) -> str:
    """What the figures don't show."""
    nudged = [r for r in records if r["data"].get("nudged")]
    labels = sorted({r["binary"]["label"] for r in nudged})
    return (
        f"\n{', '.join(labels)}: in {len(nudged)} results the program had opened a file without scrolling to it.\n"
        if nudged
        else ""
    )


def load(paths: list[Path]) -> list[Record]:
    files = [f for p in paths for f in (sorted(p.glob("*.jsonl")) if p.is_dir() else [p])]
    records = [json.loads(line) for f in files for line in f.read_text().splitlines()]
    # Runs may be joined: repeat 0 of two runs is not the same repeat.
    ids: dict[tuple[str, int], int] = {}
    by_file = [(f, len(f.read_text().splitlines())) for f in files]
    origin = [str(f.parent) for f, count in by_file for _ in range(count)]
    for record, source in zip(records, origin):
        record["repeat"] = ids.setdefault((source, record["repeat"]), len(ids))
    return sorted(records, key=lambda r: r["time"])


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("raw", nargs="+", type=Path)
    parser.add_argument("--reference", default="qt")
    parser.add_argument("--before", default="before")
    parser.add_argument("--quiet-load", type=float, default=2)
    chosen = parser.parse_args()
    records = load(chosen.raw)
    if not records:
        print("no records", file=sys.stderr)
        return 1
    table = collect(records)
    labels = [label for label in dict.fromkeys(r["binary"]["label"] for r in records) if label != chosen.reference]
    rows = [row for label in sorted(labels) for row in goals(table, label, chosen.reference, chosen.before)]
    print("# Conditions\n\n" + conditions(records, chosen.quiet_load))
    print("\n# Goals\n\nPass or fail needs the whole 95% interval on one side, and 5 repeats.\n")
    print(grid(["program", "goal", "found [95%]", "limit", "verdict"], rows))
    print("\n# Does the clock see a delay?\n\n" + delays(table))
    print("\n# Latency\n\n" + percentiles(table))
    print("\n# All figures\n\n" + figures(table, chosen.reference))
    print("\n# Invalid\n\n" + invalid(records) + notes(records))
    return 0


if __name__ == "__main__":
    sys.exit(main())
