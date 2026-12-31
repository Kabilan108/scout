#!/usr/bin/env python3
"""Checks the sums of the report against values worked out by hand, and the parts of the runner that need no screen."""

import os
import statistics
import subprocess
import time
import unittest

import bench
import material
import parts
import portal
import probe
import report
from stage import Binary, key_count, typed


def record(
    label: str, repeat: int, cpu_ms: float, valid: bool = True, part: str = "edges", case: str = "top-plain"
) -> report.Record:
    window = {"cpu_ns": cpu_ms * 1e6, "children_cpu_ms": 0, "voluntary": 90, "involuntary": 30, "compositor_cpu_ns": 60e6}
    return {
        "part": part, "case": case, "repeat": repeat, "valid": valid, "problems": [] if valid else ["it broke"],
        "binary": {"label": label, "store_path": f"/nix/store/{label}", "commit": "abc"},
        "data": {"keys": 60, "typed_ns": 2e9, "window": window} if valid else {},
    }  # fmt: skip


class Sums(unittest.TestCase):
    def test_percentiles(self) -> None:
        self.assertEqual(report.percentile([4, 1, 3, 2], 50), 2.5)
        self.assertEqual(report.percentile([7], 99), 7)
        self.assertEqual(report.percentile(range(101), 95), 95)
        self.assertAlmostEqual(report.percentile([10, 20], 95), 19.5)
        values = [3.0, 9.5, 1.25, 7.0, 7.0, 2.0, 11.0]
        quartiles = statistics.quantiles(values, n=4, method="inclusive")
        self.assertEqual([report.percentile(values, p) for p in (25, 50, 75)], quartiles)

    def test_slope(self) -> None:
        self.assertEqual(report.slope([5, 5, 5]), 0)
        self.assertEqual(report.slope([1, 3, 5, 7]), 2)
        values = [2.0, 1.0, 4.0, 3.5]
        self.assertAlmostEqual(report.slope(values), statistics.linear_regression(range(4), values).slope)

    def test_the_figures_of_a_walk(self) -> None:
        found = report.measures(record("qt", 0, 120))
        self.assertEqual(found["CPU, ms/key"], [2])
        self.assertEqual(found["CPU while typing, % of a core"], [6])
        self.assertEqual(found["switches/key"], [2])
        self.assertEqual(found["compositor CPU, ms/key"], [1])

    def test_the_figures_of_idling(self) -> None:
        window = {"wall_ns": 5e9, "cpu_ns": 25e6, "voluntary": 10, "involuntary": 5}
        warm = {"cpu_until_rest_ns": 3e8, "rested_after_ns": 6e9}
        found = report.measures({"part": "idle", "data": {"window": window, "warm_up": warm, "memory_kib": {"pss": 2048}}})
        self.assertEqual((found["CPU, % of a core"], found["switches/s, voluntary"], found["PSS, MiB"]), ([0.5], [2], [2]))

    def test_growth_counts_the_second_half(self) -> None:
        pss = [100, 150, 200, 201, 202, 203]
        found = report.measures({"part": "memory", "data": {"memory_kib": [{"pss": m * 1024} for m in pss]}})
        self.assertAlmostEqual(found["PSS slope, MiB/round, 2nd half"][0], 1)
        self.assertEqual(found["PSS growth in all, MiB"], [103])

    def test_a_ratio_and_its_interval(self) -> None:
        base = {i: [10.0 + i] for i in range(7)}
        double = {i: [2 * v[0]] for i, v in base.items()}
        found = report.estimate(double, report.median, base)
        # Repeats are drawn in pairs, so a fixed ratio has no spread at all.
        self.assertEqual((found.value, found.low, found.high, found.repeats), (2, 2, 2, 7))
        self.assertEqual(report.estimate({0: [1.0]}, report.median, {1: [1.0]}).repeats, 0)

    def test_the_interval_covers_the_truth(self) -> None:
        draw, hits = report.random.Random(5), 0
        report.ROUNDS, rounds = 300, report.ROUNDS
        for _ in range(200):
            found = report.estimate({i: [draw.gauss(50, 5)] for i in range(15)}, statistics.fmean)
            hits += found.low <= 50 <= found.high
        report.ROUNDS = rounds
        self.assertTrue(0.86 <= hits / 200 <= 0.99, hits)

    def timed(self, floor: list[float], added: float) -> dict[report.Key, report.Samples]:
        """What the reference program shows without a delay, and with one of 10 ms that adds `added`."""
        table = {}
        for ms, extra in ((0, 0), (10, added)):
            table["validate", f"delay-{ms}", report.VISIBLE, "floor"] = {r: [v + extra for v in floor] for r in range(5)}
            table["validate", f"delay-{ms}", report.DELAYED, "floor"] = {r: [float(ms)] for r in range(5)}
        return table

    def test_the_clock_has_a_floor_and_an_error(self) -> None:
        found = report.clock(self.timed([1.0, 2.0, 3.0], 10), "validate")
        assert found
        self.assertEqual((found.floor, found.floor_p95, found.error, found.is_fine), (2, 3, 1, True))
        coarse = report.clock(self.timed([1.0, 5.0, 9.0], 10), "validate")
        self.assertFalse(coarse and coarse.is_fine)
        self.assertIsNone(report.clock({}, "latency"))

    def test_an_added_delay_has_to_be_seen(self) -> None:
        line = lambda added: [
            c.strip() for c in report.delays(self.timed([1.0, 2.0, 3.0], added)).splitlines()[-1].split("|")[1:-1]
        ]
        self.assertEqual(line(10.5), ["floor", "key", "10", "10.00", "10.5 [10.5, 10.5]", "+0.50", "yes"])
        self.assertEqual(line(5)[-2:], ["-5.00", "NO"])
        self.assertIn("not checked", report.delays({}))

    def test_a_part_is_judged_by_its_own_floor(self) -> None:
        for floor, elsewhere, wanted in (([1.0, 2.0], [9.0], "pass"), ([1.0, 9.0], [1.0], "unknown"), (None, [1.0], "unknown")):
            table = self.timed(elsewhere, 10)
            if floor:
                table["latency", "key-to-row", report.VISIBLE, "floor"] = {r: floor for r in range(7)}
            table["latency", "key-to-row", report.VISIBLE, "after"] = {r: [9.0, 10.0] for r in range(7)}
            rows = {row[1]: row for row in report.goals(table, "after", "qt", "before")[0]}
            self.assertEqual(rows["one key to visible, p95, ms"][4], wanted)

    def test_processor_time_judges_and_instructions_only_support(self) -> None:
        """At an edge the limit is 0.2 of `before`."""

        def judged(cpu: float, instructions: float) -> tuple[str, str, int]:
            key = ("edges", "top-plain")
            table = {(*key, measure, "before"): {r: [10.0] for r in range(7)} for measure in report.COSTS}
            for measure, value in zip(report.COSTS, (cpu, instructions)):
                table[(*key, measure, "after")] = {r: [value] for r in range(7)}
            rows, disagree = report.goals(table, "after", "qt", "before")
            by_goal = {row[1].strip(): row[4] for row in rows}
            goal = "at an edge, times before: top-plain"
            return by_goal[f"CPU {goal}"], by_goal[f"instructions {goal}"], len(disagree)

        self.assertEqual(judged(1, 1), ("pass", "supports", 0))
        self.assertEqual(judged(1, 9), ("pass", "DISAGREES", 1))
        self.assertEqual(judged(9, 1), ("fail", "DISAGREES", 1))

    def held(
        self, label: str, repeat: int, cpu_ms: float, rows: int, visible: float | None, wrong: str | None = None, passed: int = 29
    ) -> report.Record:
        window = {"cpu_ns": cpu_ms * 1e6, "children_cpu_ms": 0, "voluntary": 0, "involuntary": 0, "compositor_cpu_ns": 0}
        preview = {"visible": None if visible is None else {"read": visible, "committed": visible}, "failure": wrong}
        preview |= {"on_the_way": passed, "from_elsewhere": []}
        found = record(label, repeat, 0, part="hold", case="small-png-j-preview")
        data = {
            "rows": rows,
            "held_ns": 2e9,
            "hold": window,
            "settle": window | {"cpu_ns": 30e6},
            "expected_rows": 65,
            "preview": preview,
        }
        return found | {"data": data}

    def test_a_hold_counts_what_was_put_off(self) -> None:
        found = report.measures(self.held("qt", 0, 90, 60, 25))
        self.assertEqual((found[report.IN_ALL], found["CPU, settling, ms"], found[report.FINAL]), ([2], [30], [25]))
        self.assertEqual((found[report.TOTAL], found[report.PER_PREVIEW]), ([120], [4]))
        self.assertEqual((found["CPU, held, ms/row"], found["CPU while held, % of a core"]), ([1.5], [4.5]))

    def test_a_wrong_preview_is_a_failure_and_not_a_gap(self) -> None:
        records = [self.held("qt", i, 90, 60, 25) for i in range(7)] + [self.held("after", i, 90, 60, 20) for i in range(6)]
        records.append(self.held("after", 6, 90, 60, None, "at rest it shows the preview of row 12, and the cursor is on row 70"))
        table = report.collect(records)
        rows = {row[1]: row for row in report.goals(table, "after", "qt", "before")[0]}
        self.assertEqual(rows["holds without the right preview at rest: small-png-j-preview"][2:], ["1 of 7", "0", "fail"])
        self.assertEqual(max(report.pooled(table["hold", "small-png-j-preview", report.FINAL, "after"], range(7))), report.NEVER)
        self.assertIn("row 12", report.hold_failures(records))
        self.assertIn("never", report.figures(table, "qt", "before"))

    def test_skipped_previews_never_look_like_speed(self) -> None:
        def judged(passed: int) -> tuple[str, str, str]:
            records = [self.held("qt", i, 90, 60, 25) for i in range(7)]
            records += [self.held("after", i, 6, 60, 25, passed=passed) for i in range(7)]
            table = report.collect(records)
            rows = {row[1]: row[4] for row in report.goals(table, "after", "qt", "before")[0]}
            case = "small-png-j-preview"
            cost = rows[f"CPU per row of a held key, times qt: {case}"]
            return (
                cost,
                rows[f"holds with under 5 previews on the way: {case}"],
                report.skimming(table, "qt") + report.hold_failures(records),
            )

        self.assertEqual(judged(28)[:2], ("pass", "pass"))
        self.assertNotIn("FEWER", judged(28)[2])
        self.assertEqual(judged(10)[:2], ("no pass. FEWER PREVIEWS: 10 against 29", "pass"))
        self.assertEqual(judged(1)[1], "fail")
        self.assertIn("FEWER PREVIEWS: 1 against 29", judged(1)[2])
        self.assertIn("only 1 previews on the way over 60 rows", judged(1)[2])

    def test_different_distances_are_pointed_out(self) -> None:
        records = [self.held("qt", 0, 90, 66, 25), self.held("after", 0, 90, 60, 25)]
        self.assertIn("10%, so compare per row only", report.distances(records))
        self.assertNotIn("only", report.distances([self.held("qt", 0, 90, 60, 25), self.held("after", 0, 90, 61, 25)]))

    def test_a_preview_that_was_there_already_is_no_division_by_zero(self) -> None:
        ratio = lambda value, base: report.estimate({0: [value]}, report.median, {0: [base]}).value
        self.assertEqual((ratio(0, 0), ratio(report.NEVER, 0), report.number(ratio(5, 0))), (1, report.NEVER, "-"))
        records = [self.held("qt", i, 90, 60, 0.0) for i in range(7)] + [self.held("after", i, 90, 60, 9) for i in range(7)]
        rows = {row[1]: row for row in report.goals(report.collect(records), "after", "qt", "before")[0]}
        found = rows["final preview after the release, ms later than qt: small-png-j-preview"]
        self.assertEqual(found[2:], ["9 [9, 9]", "17", "pass"])

    def test_never_is_worse_than_any_number(self) -> None:
        self.assertEqual(report.percentile([1, 2, report.NEVER], 50), 2)
        self.assertEqual(report.percentile([1, report.NEVER, report.NEVER], 50), report.NEVER)
        self.assertEqual(
            report.verdict(
                report.estimate({i: [report.NEVER] for i in range(7)}, report.median, {i: [1.0] for i in range(7)}), 1
            ),
            "fail",
        )

    def test_held_keys_that_share_a_picture(self) -> None:
        sample = lambda ms, shared: {"visible": {"read": ms, "committed": ms - 1}, "shared": shared}
        found = report.measures({"part": "held", "data": {"samples": [sample(40, True), sample(7, False)]}})
        self.assertEqual((found[report.VISIBLE], found[report.SHARED]), ([40, 7], [100, 0]))

    def test_verdicts_need_the_whole_interval(self) -> None:
        judge = lambda low, high, n=7: report.verdict(report.Estimate((low + high) / 2, low, high, n), 2)
        self.assertEqual([judge(1, 2), judge(2.1, 3), judge(1, 3), judge(1, 1.5, 4)], ["pass", "fail", "unknown", "unknown"])

    def test_invalid_runs_are_listed_and_not_counted(self) -> None:
        records = [record("before", i, 100) for i in range(6)] + [record("before", 6, 0, valid=False)]
        records += [record("after", i, 10) for i in range(7)]
        table = report.collect(records)
        self.assertEqual(len(table["edges", "top-plain", "CPU, ms/key", "before"]), 6)
        self.assertIn("1 of 14", report.invalid(records))
        self.assertIn("it broke", report.invalid(records))
        rows = {row[1]: row for row in report.goals(table, "after", "qt", "before")[0]}
        self.assertEqual(rows["CPU at an edge, times before: top-plain"][4], "pass")
        self.assertEqual(rows["steady idle CPU, % of a core"][4], "unknown")


class Runner(unittest.TestCase):
    def test_neighbouring_texts_are_one(self) -> None:
        keys = typed("l", "-s", "250", "jj", "h", "/a", "-k", "Return", "n", "-M", "ctrl", "k", "-m", "ctrl")
        self.assertEqual(keys, ["l", "-s", "250", "jjh/a", "-k", "Return", "n", "-M", "ctrl", "k", "-m", "ctrl"])
        self.assertEqual(key_count(keys), 9)

    def test_every_program_has_its_turn_in_each_repeat(self) -> None:
        programs = [Binary(label, bench.Path("/"), "") for label in "abc"]
        turns = bench.turns(programs, 20, 1)
        for repeat in range(20):
            self.assertEqual(sorted(b.label for r, _, b in turns if r == repeat), ["a", "b", "c"])
        self.assertGreater(len({tuple(b.label for r, _, b in turns if r == n) for n in range(20)}), 3)

    def test_a_hold_of_the_machine_has_an_end(self) -> None:
        self.assertEqual(bench.batches(7, 48, 4, 480), [[0, 1], [2, 3], [4, 5], [6]])
        self.assertEqual(bench.batches(3, 5, 2, 480), [[0, 1, 2]])
        self.assertEqual(bench.batches(2, 900, 4, 480), [[0], [1]])

    def test_a_variant_sets_what_rune_may_draw_with(self) -> None:
        os.environ["RUNE_CPU_FIRST"] = "off"
        asked = {r: Binary("a", bench.Path("/"), "", r).environment.get("RUNE_CPU_FIRST") for r in ("auto", "gpu", "cpu")}
        del os.environ["RUNE_CPU_FIRST"]
        self.assertEqual(asked, {"auto": None, "gpu": None, "cpu": "only"})

    def test_perf_counts_a_process_that_runs_already(self) -> None:
        if not probe.can_count():
            self.skipTest("perf can't count here")
        count = probe.Instructions(os.getpid())
        count.start()
        sum(range(1_000_000))
        self.assertGreater(count.stop()["instructions"], 1_000_000)

    def test_a_process_that_never_runs_has_no_instructions(self) -> None:
        if not probe.can_count():
            self.skipTest("perf can't count here")
        with subprocess.Popen(["sleep", "5"]) as sleeper:
            time.sleep(0.2)
            window = probe.Window(sleeper.pid, os.getpid(), instructions=True)
            time.sleep(0.2)
            counted = window.stop()
            sleeper.kill()
        self.assertEqual((counted["cpu_ns"], counted["instructions"]), (0, 0))

    def test_the_right_preview_is_the_last_one_and_stays(self) -> None:
        def final(*shown: int | None, now: int | None = 70, settled: bool = True) -> tuple[float | None, str | None]:
            frames = [[0, 1_000_000 * (i + 1), number] for i, number in enumerate(shown)]
            found = parts._final_preview(
                {"frames": frames, "before": 10, "released": 0, "settled": settled, "quiet_ms": 100}, 70, now
            )
            return found["visible"] and found["visible"]["read"], found["failure"]

        self.assertEqual(final(12, None, 70), (3, None))
        # Seen on the way, then replaced by another file's: the first time doesn't count.
        self.assertEqual(final(70, 69, 70, 70), (3, None))
        self.assertIn("the preview of row 12", str(final(12, now=12)[1]))
        self.assertIn("no file's preview", str(final(None, now=None)[1]))
        self.assertIn("came later", str(final(12)[1]))
        self.assertIn("never settled", str(final(12, 70, settled=False)[1]))

    def test_the_previews_that_came_by_are_named(self) -> None:
        passing = [[0, n * 1_000_000, number] for n, number in enumerate((12, None, 14, 14, 99, 20))]
        found = parts._passed_previews({"passing": passing, "pressed": 0}, 10, 20)
        self.assertEqual((found["on_the_way"], found["from_elsewhere"]), (2, [99]))
        self.assertEqual(found["came"][0], [12, 0])

    def test_barcodes_tell_their_numbers_apart(self) -> None:
        codes = [tuple(material.barcode(number)) for number in range(256)]
        fewest = min(sum(a != b for a, b in zip(one, other)) for i, one in enumerate(codes) for other in codes[:i])
        self.assertGreaterEqual(fewest, 2)

    def test_a_standstill_of_the_disk_is_no_result(self) -> None:
        judge = lambda full, elapsed: probe.stood_still({"io_full_us": full}, elapsed)
        self.assertIn("2.6 s of 6", judge(2_600_000, 6))
        self.assertEqual([judge(400_000, 6), judge(2_600_000, 60), probe.stood_still({}, 6)], ["", "", ""])
        self.assertGreaterEqual(probe.wait_for_disk(0), 0)

    def test_names_sort_by_row(self) -> None:
        names = [material.item(row) for row in range(1200)]
        self.assertEqual(names, sorted(names))
        self.assertEqual(material.preview_names(), sorted(material.preview_names()))

    def test_the_process_clock_counts_ended_threads(self) -> None:
        def burn() -> None:
            until = time.thread_time() + 0.05
            while time.thread_time() < until:
                pass

        before = probe.cpu_ns(os.getpid())
        window = probe.Window(os.getpid(), os.getpid())
        thread = probe.threading.Thread(target=burn)
        thread.start()
        thread.join()
        counted = window.stop()
        self.assertGreater(probe.cpu_ns(os.getpid()) - before, 49e6)
        self.assertGreater(counted["cpu_ns"], 49e6)
        self.assertLess(abs(counted["cpu_ns"] - counted["cpu_unseen_ns"] - sum(t["cpu_ns"] for t in counted["threads"])), 5e6)

    def test_a_dbus_message(self) -> None:
        hello = portal.message(1, portal.BUS, "Hello", "", b"")
        self.assertEqual(hello[:4], b"l\x01\x00\x01")
        self.assertEqual(len(hello) % 8, 0)
        self.assertIn(b"\x03\x01s\0\x05\0\0\0Hello\0", hello)


if __name__ == "__main__":
    unittest.main()
