"""What is measured. Each function measures one binary once, and hands every result to `emit`.

A step that did not reach its state raises Invalid. The runner then records every case that is still missing as
invalid, with the reason."""

import json
import os
import random
import subprocess
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import material
import probe
from portal import Portal
from stage import NOISE, Binary, Invalid, Scout, Stage, key_count, prepare_config, typed

# The CPU and the GPU draw letters a little differently, and Rune changes from one to the other while it starts.
# A listing without its names would miss over 5,000 pixels.
START_NOISE = 1200


@dataclass
class Turn:
    stage: Stage
    binary: Binary
    files: Path
    emit: Callable[..., None]
    random: random.Random
    options: dict[str, Any]


def _times(
    stage: Stage, keys: list[str], quiet: int, limit: int = 8000, held: tuple[int, int] = (0, 0), awaited: str = "-"
) -> dict[str, Any]:
    return json.loads(stage.tell("time", quiet, limit, *held, awaited, *keys))


def finished(result: dict[str, Any], area: str) -> dict[str, float] | None:
    """When an area had its last look: the first picture from which on it differs from the final one by noise only."""
    index = len(result["pictures"])
    while index and result["pictures"][index - 1]["left"][area] <= NOISE:
        index -= 1
    if index == len(result["pictures"]):
        return None
    picture = result["pictures"][index]
    return {name: (picture[name] - result["pressed"]) / 1e6 for name in ("committed", "read")}


def idle(turn: Turn) -> None:
    scout = Scout(turn.stage, turn.binary, turn.files / "small" / material.item(20))
    try:
        scout.wait_shown()
        warm = scout.warm_up(5)
        window = probe.Window(scout.pid, turn.stage.sway)
        time.sleep(turn.options["idle_seconds"])
        counted = window.stop()
        scout.alive()
        memory, backend = probe.memory_kib(scout.pid), scout.backend()
        scout.expect(turn.files / "small" / material.item(20))
        turn.emit("idle", {"warm_up": warm, "window": counted, "memory_kib": memory}, backend)
    finally:
        scout.close()


def _walk(turn: Turn, scout: Scout, keys: list[str], interval_us: int) -> dict[str, Any]:
    count = key_count(keys)
    if not probe.drain(scout.pid):
        raise Invalid("scout was busy before the keys")
    window = probe.Window(scout.pid, turn.stage.sway)
    sent = json.loads(turn.stage.tell("pace", interval_us, *keys))
    quiet = probe.drain(scout.pid)
    counted = window.stop()
    scout.alive()
    if sent["sent"] != count:
        raise Invalid(f"{sent['sent']} keys went out, not {count}")
    if not quiet:
        raise Invalid("scout was still busy 5 s after the keys")
    if sent["latest_us"] > turn.options["late_ms"] * 1000:
        raise Invalid(f"a key went out {sent['latest_us']} us late")
    return {
        "keys": count,
        "latest_us": sent["latest_us"],
        "interval_us": interval_us,
        "typed_ns": sent["last"] - sent["first"],
        "window": counted,
    }


def _practise(turn: Turn, scout: Scout, keys: str = "jjjjkkkk") -> None:
    """Every kind of text once, there and back: the first of each loads its highlighter, which no later key pays for."""
    turn.stage.tell("pace", 150_000, keys)
    if not probe.drain(scout.pid):
        raise Invalid("scout was still busy 5 s after the first keys")


RATES = {"repeat": (33_333, 36, 29), "fast": (8_333, 90, 83)}


def _hide_preview(turn: Turn) -> None:
    turn.stage.tell("settle", 150, 8000)
    turn.stage.tell("keep", "shown")
    turn.stage.keys("zp", settle=300)
    if turn.stage.count("differing", "shown", "preview") < 2000:
        raise Invalid("zp did not hide the preview")


def navigation(folder: str) -> Callable[[Turn], None]:
    def part(turn: Turn) -> None:
        """Down more often than up, so that the row at the end shows that every key counted."""
        row = 30 if folder == "small" else material.FOLDERS[folder] // 2
        scout = Scout(turn.stage, turn.binary, turn.files / folder / material.item(row))
        try:
            scout.wait_shown()
            scout.warm_up(3.5)
            _practise(turn, scout)
            for preview in ("preview", "plain"):
                if preview == "plain":
                    _hide_preview(turn)
                for rate, (interval, down, up) in RATES.items():
                    result = _walk(turn, scout, ["j" * down + "k" * up], interval)
                    row += down - up
                    scout.expect(turn.files / folder / material.item(row))
                    turn.emit(f"{folder}-{rate}-{preview}", result | {"nudged": scout.nudged}, scout.backend())
        finally:
            scout.close()

    return part


def edges(turn: Turn) -> None:
    """Three rows from the edge, so the first keys have to move. One step back at the end shows that keys still count."""
    count = material.FOLDERS["small"]
    scout = Scout(turn.stage, turn.binary, turn.files / "small" / material.item(3))
    try:
        scout.wait_shown()
        scout.warm_up(3.5)
        _practise(turn, scout)
        for preview in ("preview", "plain"):
            if preview == "plain":
                _hide_preview(turn)
            for edge, jump, away, into, last in (("top", "gg", "jjj", "k", 0), ("bottom", "G", "kkk", "j", count - 1)):
                turn.stage.keys(jump)
                turn.stage.keys(away)
                scout.expect(turn.files / "small" / material.item(abs(last - 3)))
                turn.stage.keys(into * 3)
                scout.expect(turn.files / "small" / material.item(last))
                result = _walk(turn, scout, [into * 60], 33_333)
                scout.expect(turn.files / "small" / material.item(last))
                turn.stage.keys(away[0])
                scout.expect(turn.files / "small" / material.item(abs(last - 1)))
                turn.emit(f"{edge}-{preview}", result, scout.backend())
    finally:
        scout.close()


def browse(turn: Turn) -> None:
    """Folders, ends of the list, a search and tabs. Pauses follow what lists a folder, since Qt applies keys that come
    sooner to the folder before."""
    tree = turn.files / "tree"
    pause = ["-s", "250"]
    once = ["l", *pause, "jjjjjjjjjj", "h", *pause, "j", "l", *pause, "Ggg", "/item-0001", "-k", "Return", "nN"]
    once += ["gn", *pause, "jj", "gp", *pause, "jjj", "gt", *pause, "q", *pause]
    keys = typed(*once, "h", *pause, "k", *once)
    scout = Scout(turn.stage, turn.binary, tree / "alpha")
    try:
        scout.wait_shown()
        turn.stage.keys("h", settle=300)
        scout.warm_up(3.5)
        scout.expect(tree / "alpha")
        result = _walk(turn, scout, keys, 33_333)
        scout.expect(tree / "beta" / material.item(103))
        turn.emit("browse", result, scout.backend())
    finally:
        scout.close()


def latency(turn: Turn) -> None:
    row = 5
    scout = Scout(turn.stage, turn.binary, turn.files / "small" / material.item(row))
    try:
        scout.wait_shown()
        scout.warm_up(3.5)
        _practise(turn, scout)
        samples = []
        for _ in range(turn.options["latency_samples"]):
            key = "j" if row < 8 else "k" if row > 22 else turn.random.choice("jk")
            time.sleep(turn.random.uniform(0, 0.12))
            result = _times(turn.stage, [key], 60)
            row += 1 if key == "j" else -1
            samples.append(
                {
                    "key": key,
                    "list": finished(result, "list"),
                    "preview": finished(result, "preview"),
                    "pictures": len(result["pictures"]),
                }
            )
        scout.expect(turn.files / "small" / material.item(row))
        missing = sum(s["list"] is None for s in samples)
        turn.emit("key-to-list", {"samples": samples}, scout.backend(), [f"{missing} keys changed no row"] if missing else [])
    finally:
        scout.close()


def validate(turn: Turn) -> None:
    """Shows that the clock sees a delay. First with a program that draws after a known time, then with scout itself, held
    for a known time by SIGSTOP."""
    for delay in (0, 10, 25):
        control = subprocess.Popen(
            [os.environ["SCOUT_HARNESS_INPUT"], "--control", str(delay)], stdout=subprocess.PIPE, text=True
        )
        try:
            turn.stage.tell("change", 250, 8000)
            assert control.stdout
            samples = []
            for _ in range(15):
                time.sleep(turn.random.uniform(0, 0.05))
                result = _times(turn.stage, ["j"], 60)
                got, drawn = map(int, control.stdout.readline().split())
                shown = finished(result, "list")
                samples.append(
                    {
                        "list": shown,
                        "key_arrived": (got - result["pressed"]) / 1e6,
                        "handed_over": (drawn - result["pressed"]) / 1e6,
                    }
                )
            turn.emit(f"control-{delay}", {"delay_ms": delay, "samples": samples}, probe.backend(control.pid, ""))
        finally:
            control.kill()
            control.wait()
            turn.stage.tell("settle", 150, 8000)
    scout = Scout(turn.stage, turn.binary, turn.files / "small" / material.item(5))
    try:
        scout.wait_shown()
        scout.warm_up(3.5)
        for pause in (0, 25):
            samples = []
            for i in range(15):
                time.sleep(turn.random.uniform(0, 0.05))
                result = _times(turn.stage, ["jk"[i % 2]], 60, held=(scout.pid if pause else 0, pause))
                samples.append({"list": finished(result, "list")})
            turn.emit(f"held-{pause}", {"delay_ms": pause, "samples": samples}, scout.backend())
    finally:
        scout.close()


def _opening(turn: Turn, start: Callable[[], int], names: tuple[str, str]) -> tuple[dict[str, Any], list[str]]:
    """Times from what `start` returns to the first picture, the finished listing, and the first key's effect."""
    turn.stage.tell("opening", "list", START_NOISE, *names, 15000, "j")
    began = start()
    result = json.loads(turn.stage.answer())
    since = lambda at: at and {"committed": (at[0] - began) / 1e6, "read": (at[1] - began) / 1e6}
    data = {name: since(result[name]) for name in ("window", "listing", "acted")}
    data["key_sent"] = result["pressed"] and (result["pressed"] - began) / 1e6
    return data, [f"no {name}" for name in ("window", "listing", "acted") if data[name] is None]


def _keep_pictures(turn: Turn, names: tuple[str, str]) -> None:
    turn.stage.tell("settle", 200, 8000)
    turn.stage.tell("keep", names[0])
    turn.stage.keys("j", settle=300)
    turn.stage.tell("keep", names[1])


def startup(turn: Turn) -> None:
    """A new process each time. Files, libraries and the driver's shader cache are warm from the first, untimed start."""
    names = (f"{turn.binary.label}-ready", f"{turn.binary.label}-acted")
    target = turn.files / "small" / material.item(3)
    scout = Scout(turn.stage, turn.binary, target)
    try:
        scout.wait_shown()
        scout.warm_up(3)
        _keep_pictures(turn, names)
        scout.expect(target.with_name(material.item(4)))
    finally:
        scout.close()
    for i in range(turn.options["starts"]):
        started: list[Scout] = []

        def start() -> int:
            started.append(Scout(turn.stage, turn.binary, target))
            return started[0].started

        data, problems = _opening(turn, start, names)
        try:
            started[0].alive()
            backend = started[0].backend()
            started[0].expect(target.with_name(material.item(4)))
            started[0].check_theme()
            turn.emit(f"start-{i}", data, backend, problems)
        finally:
            started[0].close()


def previews(turn: Turn) -> None:
    """Each kind once per process, so no answer comes from scout's own memory."""
    folder = turn.files / "tree" / "shown"
    names = material.preview_names()
    scout = Scout(turn.stage, turn.binary, folder / names[0])
    try:
        scout.wait_shown()
        scout.warm_up(3.5)
        for i, kind in enumerate(material.SUFFIXES):
            turn.stage.tell("settle", 200, 8000)
            turn.stage.tell("keep", "rest")
            awaited = f"preview:{material.MARK}:60:4000" if kind in material.MARKED else "-"
            result = _times(turn.stage, ["j"], 700, 20000, awaited=awaited)
            shown = finished(result, "preview")
            problems = [] if shown else ["the preview did not change"]
            if kind not in material.MARKED and (changed := turn.stage.count("differing", "rest", "preview")) < 4000:
                problems.append(f"only {changed} pixels of the preview changed")
            pictures = [{"read": (p["read"] - result["pressed"]) / 1e6, "left": p["left"]["preview"]} for p in result["pictures"]]
            turn.stage.screenshot(f"preview-{turn.binary.label}-{kind}")
            scout.expect(folder / names[2 * i + 1])
            turn.emit(kind, {"finished": shown, "pictures": pictures}, scout.backend(), problems)
            if i + 1 < len(material.SUFFIXES):
                turn.stage.keys("j", settle=300)
    finally:
        scout.close()


def memory(turn: Turn) -> None:
    """The same round of folders, previews, tabs and prompts, over and over. It ends where it began."""
    tree = turn.files / "tree"
    wait, look = ["-s", "120"], ["-s", "60"]
    shown = [part for _ in material.preview_names()[1:] for part in ("j", *look)]
    keys = [
        "l",
        *wait,
        "jjjjgg",
        "h",
        *wait,
        "j",
        "l",
        *wait,
        "jjjjgg",
        "h",
        *wait,
        "j",
        "l",
        *wait,
        *shown,
        *wait,
        "gg",
        "h",
        *wait,
    ]
    keys += ["gn", *wait, "j", *wait, "q", *wait, "-M", "ctrl", "k", "-m", "ctrl", *wait, "-k", "Escape", *wait]
    keys += ["r", *wait, "-k", "Escape", *wait, "kk"]
    scout = Scout(turn.stage, turn.binary, tree / "alpha")
    try:
        scout.wait_shown()
        turn.stage.keys("h", settle=300)
        scout.warm_up(3.5)
        samples = [probe.memory_kib(scout.pid)]
        for _ in range(turn.options["memory_rounds"]):
            turn.stage.tell("pace", 12_000, *typed(*keys))
            probe.drain(scout.pid, 3)
            scout.expect(tree / "alpha")
            samples.append(probe.memory_kib(scout.pid))
        scout.alive()
        turn.emit("rounds", {"memory_kib": samples}, scout.backend())
    finally:
        scout.close()


def chooser(turn: Turn) -> None:
    """From the call to the portal until the dialog's list is drawn and a key works in it. Enter then has to answer with
    the file that the key moved to."""
    prepare_config()
    names = ("dialog-ready", "dialog-acted")
    folder = turn.files / "small"
    with Portal(turn.stage.home / "portal", turn.binary.path) as portal:

        def answered() -> None:
            turn.stage.keys("-k", "Return")
            code, body = portal.client.response()
            if code != 0 or f"file://{folder / material.item(1)}".encode() not in body:
                raise Invalid(f"the dialog answered {code} without the expected file")
            turn.stage.tell("settle", 250, 8000)

        portal.ask("first", folder)
        turn.stage.tell("change", 1500, 20000)
        _keep_pictures(turn, names)
        answered()
        for case in ("running", "on-demand"):
            if case == "on-demand":
                portal.end_service()
                time.sleep(0.3)
            before = portal.owner()
            if (before is None) != (case == "on-demand"):
                raise Invalid(f"the service was in the wrong state for {case}")
            data, problems = _opening(turn, lambda case=case: portal.ask(case.replace("-", ""), folder), names)
            service = portal.owner()
            if service is None:
                raise Invalid("no service after the dialog")
            backend = probe.backend(service, (turn.stage.home / "portal/bus.log").read_text(errors="replace"))
            if problems:
                turn.emit(case, data, backend, problems)
                raise Invalid(f"{case}: the dialog never became usable")
            answered()
            turn.emit(case, data, backend)


@dataclass(frozen=True)
class Part:
    run: Callable[[Turn], None]
    cases: tuple[str, ...]
    refresh: int  # of the output, in Hz


def _walks(folder: str) -> Part:
    return Part(navigation(folder), tuple(f"{folder}-{rate}-{p}" for p in ("preview", "plain") for rate in RATES), 60)


def parts(options: dict[str, Any]) -> dict[str, Part]:
    fine = options["timing_refresh"]
    return {
        "validate": Part(validate, ("control-0", "control-10", "control-25", "held-0", "held-25"), fine),
        "idle": Part(idle, ("idle",), 60),
        "nav-small": _walks("small"),
        "nav-medium": _walks("medium"),
        "nav-large": _walks("large"),
        "browse": Part(browse, ("browse",), 60),
        "edges": Part(edges, tuple(f"{e}-{p}" for p in ("preview", "plain") for e in ("top", "bottom")), 60),
        "latency": Part(latency, ("key-to-list",), fine),
        "startup": Part(startup, tuple(f"start-{i}" for i in range(options["starts"])), fine),
        "previews": Part(previews, tuple(material.SUFFIXES), fine),
        "memory": Part(memory, ("rounds",), 60),
        "chooser": Part(chooser, ("running", "on-demand"), fine),
    }
