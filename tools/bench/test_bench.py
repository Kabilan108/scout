#!/usr/bin/env python3
"""Checks the sums of the report against values worked out by hand, and the parts of the runner that need no screen."""

import os
import statistics
import subprocess
import time
import unittest

import bench
import material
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
        self.assertEqual(line(10.5), ["floor", "10", "10.00", "10.5 [10.5, 10.5]", "+0.50", "yes"])
        self.assertEqual(line(5)[-2:], ["-5.00", "NO"])
        self.assertIn("not checked", report.delays({}))

    def test_a_part_is_judged_by_its_own_floor(self) -> None:
        for floor, elsewhere, wanted in (([1.0, 2.0], [9.0], "pass"), ([1.0, 9.0], [1.0], "unknown"), (None, [1.0], "unknown")):
            table = self.timed(elsewhere, 10)
            if floor:
                table["latency", "key-to-row", report.VISIBLE, "floor"] = {r: floor for r in range(7)}
            table["latency", "key-to-row", report.VISIBLE, "after"] = {r: [9.0, 10.0] for r in range(7)}
            rows = {row[1]: row for row in report.goals(table, "after", "qt", "before")}
            self.assertEqual(rows["one key to visible, p95, ms"][4], wanted)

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
        rows = {row[1]: row for row in report.goals(table, "after", "qt", "before")}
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
