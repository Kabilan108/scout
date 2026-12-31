#!/usr/bin/env python3
"""report.py RAW...: tables from the raw data of bench.py. RAW is a folder or .jsonl files.

An interval comes from a bootstrap over repeats: each of 2,000 rounds draws whole repeats with replacement, the same ones for
both programs, and takes the 2.5th and the 97.5th percentile of what comes out."""

import argparse
import json
import random
import statistics
import sys
from collections import defaultdict
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ROUNDS = 2000
FEWEST_REPEATS = 5
# Of the raw data, as in bench.py.
FORMAT = 3
# The label of the reference program.
FLOOR = "floor"
# In ms, for the 95th percentile of the reference program. A clock that costs more can't judge a goal of 16 ms.
COARSEST_CLOCK = 4

VISIBLE = "row visible, ms"
COMMITTED = "row handed to the output, ms"
SHARED = "in one picture with the next, %"
DELAYED = "really delayed, ms"
FINAL = "release until the final preview, ms"
IN_ALL = "CPU, held and settling, ms/row"
INSTRUCTIONS_IN_ALL = "instructions, held and settling, million/row"
# In the label of a build that is the default in all but its preview policy.
SAME_POLICY = "-same-policy"
NEVER = float("inf")

Record = dict[str, Any]
# The samples of each repeat.
Samples = dict[int, list[float]]
COSTS = ("CPU, ms/key", "instructions, million/key")
Statistic = Callable[[list[float]], float]


def percentile(values: Iterable[float], p: float) -> float:
    """With linear interpolation between the two nearest values, as numpy does it."""
    ordered = sorted(values)
    at = (len(ordered) - 1) * p / 100
    low = int(at)
    high = min(low + 1, len(ordered) - 1)
    if at == low or ordered[low] == ordered[high]:  # also where one of them never happened
        return ordered[low]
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
        if other == NEVER:
            return float("nan") if value == NEVER else 0.0
        return value / other if other else float("inf") if value else 1.0

    draw = random.Random(1)
    rounds = [of(draw.choices(repeats, k=len(repeats))) for _ in range(ROUNDS)]
    return Estimate(of(repeats), percentile(rounds, 2.5), percentile(rounds, 97.5), len(repeats))


def verdict(found: Estimate, limit: float) -> str:
    """Pass or fail only if the whole interval is on one side of the limit."""
    if found.repeats < FEWEST_REPEATS:
        return "unknown"
    return "pass" if found.high <= limit else "fail" if found.low > limit else "unknown"


def rates(window: dict[str, Any], per: float, unit: str) -> dict[str, float]:
    """What a process did, for each key or second."""
    found = {
        f"CPU, ms/{unit}": (window["cpu_ns"] / 1e6 + window["children_cpu_ms"]) / per,
        f"switches/{unit}": (window["voluntary"] + window["involuntary"]) / per,
        f"compositor CPU, ms/{unit}": window["compositor_cpu_ns"] / 1e6 / per,
    }
    if "instructions" in window:
        found[f"instructions, million/{unit}"] = window["instructions"] / 1e6 / per
    return found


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
        if "instructions" in window:
            found["instructions, million/s"] = window["instructions"] / 1e6 / seconds
    elif part.startswith("nav-") or part in ("browse", "edges", "images"):
        found = rates(data["window"], data["keys"], "key")
        found["CPU while typing, % of a core"] = found["CPU, ms/key"] * data["keys"] / (data["typed_ns"] / 1e6) * 100
    elif part == "gif":
        found = rates(data["window"], data["window"]["wall_ns"] / 1e9, "s")
        found |= {"CPU, % of a core": found["CPU, ms/s"] / 10, "pictures/s": data["pictures_per_second"]}
    elif part == "hold" and "rows" in data:
        rows, held, settling = data["rows"], rates(data["hold"], data["rows"], "row"), rates(data["settle"], data["rows"], "row")
        found = {"rows moved": rows, "list still moves after the release, ms": data["list_still_ms"]}
        found |= {name.replace(", ", ", held, ", 1): value for name, value in held.items()}
        # What comes after the release is one preview, however far the cursor went.
        found["CPU, settling, ms"] = settling["CPU, ms/row"] * rows
        found[IN_ALL] = held["CPU, ms/row"] + settling["CPU, ms/row"]
        found["CPU while held, % of a core"] = held["CPU, ms/row"] * rows / (data["held_ns"] / 1e6) * 100
        if (name := "instructions, million/row") in held and name in settling:
            found[INSTRUCTIONS_IN_ALL] = held[name] + settling[name]
        if preview := data.get("preview"):
            # A failure counts as never, so that it can't make a median look better.
            found[FINAL] = preview["visible"]["read"] if preview["visible"] else NEVER
    elif part in ("latency", "held", "validate", "hold"):
        samples = data["samples"]
        found = {VISIBLE: [s["visible"]["read"] for s in samples], COMMITTED: [s["visible"]["committed"] for s in samples]}
        if part == "held":
            found[SHARED] = [100.0 * s["shared"] for s in samples]
        if part in ("validate", "hold"):
            # The reference program says itself how long it took from the key to its picture.
            found[DELAYED] = [
                s.get("held_for", s["handed_over"] - s["key_arrived"] if "handed_over" in s else 0) for s in samples
            ]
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
    if value == NEVER:
        return "never"
    return "-" if value != value else f"{value:.0f}" if abs(value) >= 1000 else f"{value:.3g}"


def grid(header: list[str], rows: list[list[str]]) -> str:
    widths = [max(len(row[i]) for row in [header, *rows]) for i in range(len(header))]
    line = lambda row: "| " + " | ".join(cell.ljust(width) for cell, width in zip(row, widths)) + " |"
    return "\n".join([line(header), "|" + "|".join("-" * (w + 2) for w in widths) + "|", *map(line, rows)])


def times(table: dict[Key, Samples], key: tuple[str, str, str], label: str, other: str) -> str:
    samples, base = table.get((*key, label)), table.get((*key, other))
    if label in (other, FLOOR) or not samples or not base:
        return "-"
    found = estimate(samples, median, base)
    return f"{number(found.value)} [{number(found.low)}, {number(found.high)}]"


def figures(table: dict[Key, Samples], reference: str, before: str) -> str:
    rows = []
    for (part, case, name, label), samples in table.items():
        values = pooled(samples, samples)
        spread = f"{number(percentile(values, 25))} to {number(percentile(values, 75))}"
        extremes = f"{number(min(values))} to {number(max(values))}"
        rows.append([part, case, name, label, f"{len(samples)}/{len(values)}", number(median(values)), spread, extremes])
        rows[-1] += [times(table, (part, case, name), label, other) for other in (reference, before)]
    rows.sort(key=lambda r: r[:3])
    header = ["part", "case", "measure", "program", "repeats/samples", "median", "middle half", "min to max"]
    return grid([*header, f"times {reference} [95%]", f"times {before} [95%]"], rows)


def spread(samples: Samples, statistic: Statistic = median) -> str:
    found = estimate(samples, statistic)
    return f"{number(found.value)} [{number(found.low)}, {number(found.high)}]"


def percentiles(table: dict[Key, Samples]) -> str:
    """The reference program is a row of its own. Nothing is taken off the others for it."""
    rows = []
    for case, what in (("key-to-row", "one key at a time"), ("held-key", "30 keys a second")):
        for (_, found, name, label), samples in sorted(table.items(), key=lambda item: (item[0][3] != FLOOR, item[0][3])):
            if found == case and name in (VISIBLE, COMMITTED):
                shared = table.get(("held", case, SHARED, label))
                cells = [spread(samples, lambda v, p=p: percentile(v, p)) for p in (50, 95, 99)]
                count = str(len(pooled(samples, samples)))
                rows.append(
                    [what, name, label, count, *cells, number(statistics.fmean(pooled(shared, shared))) if shared else "-"]
                )
    return grid(
        ["keys", "until", "program", "samples", "p50 [95%]", "p95 [95%]", "p99 [95%]", "% in one picture with the next"], rows
    )


@dataclass(frozen=True)
class Clock:
    """What the reference program says of the latency clock."""

    floor: float  # median of a key that only marks a row
    floor_p95: float
    error: float  # half the range that 95% of its readings are in

    @property
    def is_fine(self) -> bool:
        return self.floor_p95 <= COARSEST_CLOCK


def clock(table: dict[Key, Samples], part: str) -> Clock | None:
    """From the reference program's own turns in the same part, since the machine changes between parts."""
    cases = {"validate": "delay-0", "latency": "key-to-row", "held": "held-key", "hold": "delay-0"}
    samples = table.get((part, cases[part], VISIBLE, FLOOR))
    if not samples:
        return None
    readings = pooled(samples, samples)
    low, high = percentile(readings, 2.5), percentile(readings, 97.5)
    return Clock(median(readings), percentile(readings, 95), (high - low) / 2)


def floors(table: dict[Key, Samples]) -> str:
    rows = []
    for part in ("validate", "latency", "held", "hold"):
        if found := clock(table, part):
            fine = "yes" if found.is_fine else f"NO, p95 is over {COARSEST_CLOCK} ms"
            rows.append([part, f"{found.floor:.2f}", f"{found.floor_p95:.2f}", f"±{found.error:.2f}", fine])
    if not rows:
        return "Not measured: no part with the reference program is in this data, so no latency can be judged."
    return grid(["part", "floor, median ms", "floor, p95 ms", "stated error of one reading, ms", "fine enough to judge"], rows)


def delays(table: dict[Key, Samples]) -> str:
    """How much later the median picture came with a delay of known length than without."""
    clocks = {part: found for part in ("validate", "hold") if (found := clock(table, part))}
    if not clocks:
        return "Added delays: not checked, since neither the validate nor the hold part is in this data."
    rows = []
    order = sorted(
        table.items(), key=lambda item: (item[0][0] == "hold", item[0][3] != FLOOR, item[0][3], len(item[0][1]), item[0][1])
    )
    for (part, case, name, label), samples in order:
        without = table.get((part, "delay-0", name, label))
        if part in clocks and name == VISIBLE and case != "delay-0" and without:
            slow, fast = table[part, case, DELAYED, label], table[part, "delay-0", DELAYED, label]
            real = median(pooled(slow, slow)) - median(pooled(fast, fast))
            # The same repeats are drawn for both.
            tagged: dict[int, list[Any]] = {
                r: [(True, v) for v in samples[r]] + [(False, v) for v in without[r]] for r in samples.keys() & without.keys()
            }
            seen = estimate(tagged, _difference_of_medians)
            within = "yes" if abs(seen.value - real) <= clocks[part].error else "NO"
            what = f"{number(seen.value)} [{number(seen.low)}, {number(seen.high)}]"
            asked = case.removeprefix("delay-")
            since = "release" if part == "hold" else "key"
            rows.append(
                [label, since, asked, f"{real:.2f}", what, f"{seen.value - real:+.2f}", within if label == FLOOR else "-"]
            )
    return grid(["program", "from", "ms asked", "ms really added", "ms seen [95%]", "error, ms", "within the stated error"], rows)


def _difference_of_medians(tagged: list[Any]) -> float:
    """Of the values tagged True and the others."""
    return median(v for with_delay, v in tagged if with_delay) - median(v for with_delay, v in tagged if not with_delay)


HELD_KINDS = ("text", "png", "jpeg")


def goals(table: dict[Key, Samples], label: str, reference: str, before: str) -> tuple[list[list[str]], list[str]]:
    """Each goal with what was found, and where processor time and instructions disagree. A goal without data stays in the
    table as unknown, and so do those of latency when the clock is too coarse."""
    rows: list[list[str]] = []
    disagree: list[str] = []

    def find(key: tuple[str, str, str], statistic: Statistic, base: str | None) -> Estimate | None:
        samples, other = table.get((*key, label)), table.get((*key, base)) if base else None
        return estimate(samples, statistic, other) if samples and (other or not base) else None

    def row(goal: str, found: Estimate | None, limit: float, says: str) -> None:
        what = f"{number(found.value)} [{number(found.low)}, {number(found.high)}]" if found else "-"
        rows.append([label, goal, what, number(limit), says])

    def judge(goal: str, limit: float, key: tuple[str, str, str], statistic: Statistic = median, base: str | None = None) -> None:
        found = find(key, statistic, base)
        timed = clock(table, key[0]) if key[2] == VISIBLE else None
        coarse = key[2] == VISIBLE and not (timed and timed.is_fine)
        row(goal, found, limit, "unknown" if coarse or not found else verdict(found, limit))

    def judge_cost(what: str, limit: float, part: str, case: str, base: str, measures: tuple[str, str] = COSTS) -> None:
        """Processor time is what the goal is about. Instructions stand beside it and pass or fail nothing."""
        cpu, instructions = (find((part, case, measure), median, base) for measure in measures)
        goal = f"{what}, times {base}: {case}"
        row(f"CPU {goal}", cpu, limit, verdict(cpu, limit) if cpu else "unknown")
        says = "-"
        if cpu and instructions:
            same = (cpu.value <= limit) == (instructions.value <= limit)
            says = "supports" if same else "DISAGREES"
            if not same:
                sides = [f"{number(e.value)} ({'within' if e.value <= limit else 'over'})" for e in (cpu, instructions)]
                disagree.append(f"{label}, {goal}: the limit is {number(limit)}, CPU time {sides[0]}, instructions {sides[1]}")
        row(f"  instructions {goal}", instructions, limit, says)

    judge("steady idle CPU, % of a core", 0.5, ("idle", "idle", "CPU, % of a core"))
    judge("idle PSS, MiB (preferred)", 150, ("idle", "idle", "PSS, MiB"))
    for preview in ("preview", "plain"):
        for kind in HELD_KINDS:
            judge_cost("per row of a held key", 2, "hold", f"{kind}-{preview}", reference, (IN_ALL, INSTRUCTIONS_IN_ALL))
    for folder in ("small", "medium", "large"):
        for rate in ("repeat", "fast"):
            for preview in ("preview", "plain"):
                judge_cost("per key", 2, f"nav-{folder}", f"{folder}-{rate}-{preview}", reference)
    judge_cost("per key", 2, "browse", "browse", reference)
    if label != before:
        for case in ("top-preview", "bottom-preview", "top-plain", "bottom-plain"):
            judge_cost("at an edge", 0.2, "edges", case, before)
    for part, case, what in (("latency", "key-to-row", "one key"), ("held", "held-key", "held key")):
        for p, limit in ((95, 16), (99, 33)):
            judge(f"{what} to visible, p{p}, ms", limit, (part, case, VISIBLE), lambda v, p=p: percentile(v, p))
    judge(f"start until a key works, times {reference}", 1.25, ("startup", "start", "first key acted on, ms"), base=reference)
    for kind in HELD_KINDS:
        case = f"{kind}-preview"
        samples = table.get(("hold", case, FINAL, label))
        wrong = [value == NEVER for value in pooled(samples, samples)] if samples else []
        says = "unknown" if not samples else "fail" if any(wrong) else "pass" if len(samples) >= FEWEST_REPEATS else "unknown"
        rows.append(
            [
                label,
                f"holds without the right preview at rest: {kind}",
                f"{sum(wrong)} of {len(wrong)}" if wrong else "-",
                "0",
                says,
            ]
        )
        judge(f"release until the final preview, times {reference}: {kind}", 1, ("hold", case, FINAL), base=reference)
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
    return rows, disagree


def skipped_work(table: dict[Key, Samples], pairs: dict[str, str], reference: str) -> str:
    """The default beside the build that is the same but for its preview policy. What the policy saves is work that isn't
    done, and not the same work done faster."""
    rows = []
    wanted = {IN_ALL, INSTRUCTIONS_IN_ALL, "CPU, settling, ms", FINAL, *COSTS}
    for default, control in pairs.items():
        for (part, case, name, label), samples in table.items():
            other = table.get((part, case, name, control))
            if label != default or name not in wanted or not other:
                continue
            key = (part, case, name)
            tagged: dict[int, list[Any]] = {
                r: [(True, v) for v in other[r]] + [(False, v) for v in samples[r]] for r in samples.keys() & other.keys()
            }
            less = estimate(tagged, _difference_of_medians)
            none = " (no previews: expect none)" if case.endswith("plain") else ""
            row = [part, case + none, name, times(table, key, default, reference), times(table, key, control, reference)]
            row += [number(median(pooled(samples, samples))), number(median(pooled(other, other)))]
            rows.append([default, *row, f"{number(less.value)} [{number(less.low)}, {number(less.high)}]"])
    if not rows:
        return ""
    header = ["program", "part", "case", "measure", f"default, times {reference}", f"same policy, times {reference}"]
    return grid([*header, "default", "same policy", "skipped preview work (same policy less default) [95%]"], sorted(rows))


def hold_failures(records: list[Record]) -> str:
    """Holds after which the pane didn't come to show the file under the cursor. Each is in the figures as never."""
    failed = [r for r in records if r["valid"] and (r["data"].get("preview") or {}).get("failure")]
    rows = [[r["binary"]["label"], r["case"], str(r["repeat"]), r["data"]["preview"]["failure"]] for r in failed]
    return grid(["program", "case", "repeat", "failure"], rows) if rows else "None."


def distances(records: list[Record]) -> str:
    """How far each program went in the same time. Nothing of a hold is compared in total for that reason."""
    moved: dict[str, dict[str, list[int]]] = defaultdict(lambda: defaultdict(list))
    for r in records:
        if r["valid"] and "rows" in r["data"]:
            moved[r["case"]][r["binary"]["label"]].append(r["data"]["rows"])
    if not moved:
        return ""
    labels = sorted({label for by_label in moved.values() for label in by_label})
    rows = []
    for case, by_label in moved.items():
        every = [rows for found in by_label.values() for rows in found]
        apart = max(every) / min(every) - 1
        cells = [f"{min(by_label[label])} to {max(by_label[label])}" if label in by_label else "-" for label in labels]
        rows.append([case, *cells, f"{apart:.0%}" + (", so compare per row only" if apart > 0.05 else "")])
    return grid(["rows moved", *labels, "apart"], rows)


def conditions(records: list[Record], quiet_load: float) -> str:
    loads = [load for r in records for load in (r["load_before"][0], r["load_after"][0])]
    lines = []
    if max(loads) > quiet_load:
        lines.append(f"PRELIMINARY: the machine was busy (load up to {max(loads):.1f}; {quiet_load:g} counts as quiet).")
    lines.append("One desktop (sietch) only. Performance on a laptop is unmeasured.")
    lines.append(
        f"Load, 1 minute: {min(loads):.1f} to {max(loads):.1f}, median {median(loads):.1f}. Time: {records[0]['time']} to {records[-1]['time']}."
    )
    busy = [r["gpu_busy_before"] for r in records if r.get("gpu_busy_before") is not None]
    if busy:
        lines.append(f"Graphics card before each turn: {min(busy)} to {max(busy)}% busy, median {median(busy):.0f}%.")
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
    drivers = sorted({r["vk_driver_files"] or "not set" for r in records})
    lines.append(f"Config: {', '.join(sorted({r['config_sha256'][:12] for r in records}))}, the same text for all programs.")
    lines.append(f"VK_DRIVER_FILES, for all programs: {', '.join(drivers)}.")
    for label in sorted({r["binary"]["label"] for r in records}):
        own = [r for r in records if r["binary"]["label"] == label]
        if label == FLOOR:
            lines.append(f"{label}: the reference program, which only marks a row")
            continue
        for store in sorted({(r["binary"]["store_path"], r["binary"]["commit"], r["binary"]["renderer_asked"]) for r in own}):
            lines.append(f"{label}: {store[0]}, commit {store[1]}, asked to draw with: {store[2]}")
        drew: dict[str, set[str]] = defaultdict(set)
        for r in own:
            if r["backend"]:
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
    if any(r.get("format") != FORMAT for r in records):
        raise SystemExit(
            f"some of this was written by another version of bench.py, whose figures mean something else: format {FORMAT} is needed"
        )
    ids: dict[tuple[str, int], int] = {}
    by_file = [(f, len(f.read_text().splitlines())) for f in files]
    origin = [str(f.parent) for f, count in by_file for _ in range(count)]
    for record, source in zip(records, origin):
        record["repeat"] = ids.setdefault((source, record["repeat"]), len(ids))
    return sorted(records, key=lambda r: r["time"])


def same_policy_pairs(labels: set[str], given: list[str]) -> dict[str, str]:
    """Which build is the same-policy control of which default: `after-same-policy-cpu` of `after-cpu`, or as given."""
    pairs = {label.replace(SAME_POLICY, ""): label for label in sorted(labels) if SAME_POLICY in label}
    pairs |= dict(pair.split("=", 1) for pair in given)
    return {default: control for default, control in pairs.items() if {default, control} <= labels}


def section(records: list[Record], title: str, chosen: argparse.Namespace) -> None:
    """Everything about one output size. Sizes are never mixed."""
    table = collect(records)
    labels = {r["binary"]["label"] for r in records} - {chosen.reference, FLOOR}
    judged = [goals(table, label, chosen.reference, chosen.before) for label in sorted(labels)]
    print(f"# {title}\n\n" + conditions(records, chosen.quiet_load))
    print("\n## Latency clock\n\n" + floors(table) + "\n\n" + delays(table))
    if any(part in ("latency", "held") for part, *_ in table):
        print("\n## Latency\n\nRaw values. The floor is a row of its own and taken off nothing.\n\n" + percentiles(table))
    if moved := distances(records):
        print("\n## A key held down\n\n" + moved)
        print("\nHolds after which the right preview was not there (counted as never):\n\n" + hold_failures(records))
    if skipped := skipped_work(table, same_policy_pairs(labels, chosen.same_policy), chosen.reference):
        print(
            "\n## Skipped preview work\n\nThe default leaves out previews that a held key passes. The control has the same code but for that."
        )
        print(
            "So its column against the reference is speed with the same behavior, and the last one is work not done.\n\n"
            + skipped
        )
    print(
        "\n## Goals\n\nPass or fail needs the whole 95% interval on one side, and 5 repeats. CPU goals are judged on processor time."
    )
    print("Instructions pass or fail nothing: they support it or not, by the side of the limit that the median is on.\n")
    print(grid(["program", "goal", "found [95%]", "limit", "verdict"], [row for rows, _ in judged for row in rows]))
    disagree = [line for _, lines in judged for line in lines]
    print(
        "\nProcessor time and instructions disagree on the side of the limit:\n"
        + "\n".join(f"- {line}" for line in disagree or ["nowhere"])
    )
    print("\n## All figures\n\n" + figures(table, chosen.reference, chosen.before))
    print("\n## Invalid\n\n" + invalid(records) + notes(records) + "\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("raw", nargs="+", type=Path)
    parser.add_argument("--reference", default="qt")
    parser.add_argument("--before", default="before")
    parser.add_argument(
        "--same-policy",
        action="append",
        default=[],
        metavar="DEFAULT=CONTROL",
        help=f"a pair whose labels don't follow {SAME_POLICY}",
    )
    parser.add_argument("--quiet-load", type=float, default=2)
    chosen = parser.parse_args()
    records = load(chosen.raw)
    if not records:
        print("no records", file=sys.stderr)
        return 1
    sizes = sorted({(r["output"]["width"], r["output"]["height"], r["output"]["scale"]) for r in records})
    for size in sizes:
        own = [r for r in records if (r["output"]["width"], r["output"]["height"], r["output"]["scale"]) == size]
        section(own, f"{size[0]}x{size[1]}, scale {size[2]:g}", chosen)
    return 0


if __name__ == "__main__":
    sys.exit(main())
