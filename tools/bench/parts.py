"""What is measured. Each function measures one binary once, and hands every result to `emit`.

A step that did not reach its state raises Invalid. The runner then records every case that is still missing as
invalid, with the reason."""

import json
import random
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import material
import probe
from portal import Portal
from stage import (
    CURSOR_ROW,
    NOISE,
    Binary,
    Floor,
    Invalid,
    Scout,
    Stage,
    key_count,
    prepare_config,
    typed,
)

# The CPU and the GPU draw letters a little differently, and Rune changes from one to the other while it starts.
# A listing without its names would miss over 5,000 pixels.
START_NOISE = 1200
# The label of the reference program.
FLOOR = "floor"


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
        window = probe.Window(scout.pid, turn.stage.sway, turn.options["instructions"])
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
    window = probe.Window(scout.pid, turn.stage.sway, turn.options["instructions"])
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


def _hide_preview(turn: Turn, least: int = 2000) -> None:
    turn.stage.tell("settle", 150, 8000)
    turn.stage.tell("keep", "shown")
    turn.stage.keys("zp", settle=300)
    if turn.stage.count("differing", "shown", "preview") < least:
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


# Where a hold begins. They go over different rows, so that no direction profits from what the other loaded.
START_ROWS = {"j": 10, "k": material.HELD_FILES - 10}


def _code_columns(turn: Turn, kind: str) -> tuple[int, int]:
    """Where a preview has the two columns of its barcode. A picture is as wide as the pane at most, and in its middle. Text
    begins after the line numbers, whose width differs a little between the programs, and its blocks are wide enough for
    both."""
    left, width = turn.stage.areas["preview"][0] - 3, turn.stage.areas["preview"][2] + 7
    if kind == FLOOR:
        return left - 1 + 58, left - 1 + 94
    if kind == "text":
        return left + 64, left + 99
    shown = min(width, round(material.HELD_SIZES[kind][0] / turn.options["scale"]))
    clock, data = material.BAR_MIDDLES
    return left + (width - shown) // 2 + round(shown * clock), left + (width - shown) // 2 + round(shown * data)


# The kind of file that is also passed without previews.
PLAIN_KIND = "small-png"
HOLD_CASES = (
    *(f"{kind}-{key}-preview" for kind in material.HELD for key in START_ROWS),
    *(f"{PLAIN_KIND}-{key}-plain" for key in START_ROWS),
)


def _hold(turn: Turn, kind: str, key: str, milliseconds: int, quiet: int, released: Callable[[], None]) -> dict[str, Any]:
    """Presses a key once and lets go once. `released` runs as it goes up."""
    if (answer := turn.stage.tell("hold", *_code_columns(turn, kind), milliseconds, quiet, 20_000, key)) != "released":
        raise RuntimeError(f"harness-input says {answer!r}")
    released()
    return json.loads(turn.stage.answer())


def _final_preview(result: dict[str, Any], row: int, now: int | None) -> dict[str, Any]:
    """When the preview of the row that the cursor ended on came to stay. One of another file doesn't count, however long it
    was there. The first frame is what was on screen as the key went up, so one that was there already has its time. `now` is
    what the pane shows once the program rests."""
    frames, last = result["frames"], result["frames"][-1][2]
    failure = None
    if not result["settled"]:
        failure = "the window never settled"
    elif now != row:
        failure = "no file's preview" if now is None else f"the preview of row {now}"
        failure = f"at rest it shows {failure}, and the cursor is on row {row}"
    elif last != row:
        failure = f"the preview came later than {result['quiet_ms']} ms after everything else"
    first = len(frames)
    while first and frames[first - 1][2] == row:
        first -= 1
    seen = first < len(frames) and not failure
    since = (
        {name: (frames[first][i] - result["released"]) / 1e6 for i, name in enumerate(("committed", "read"))} if seen else None
    )
    return {"row": row, "shown": now, "visible": since, "failure": failure}


def _held_rows(turn: Turn, scout: Scout, kind: str, key: str, preview: bool) -> tuple[dict[str, Any], list[str]]:
    if not probe.drain(scout.pid):
        raise Invalid("scout was busy before the key")
    options, quiet, start = turn.options, 1500, START_ROWS[key]
    # Up to one repeat longer, by chance and alike for all programs. Otherwise each would always be let go at the same moment
    # between two repeats, which may suit one of them.
    held_ms = options["hold_ms"] + turn.random.randrange(round(1000 / options["repeat_rate"]))
    window = probe.Window(scout.pid, turn.stage.sway, options["instructions"], segments=2)
    halves: list[dict[str, Any]] = []
    result = _hold(turn, kind, key, held_ms, quiet, lambda: halves.append(window.split()))
    result["quiet_ms"] = quiet
    rested = probe.drain(scout.pid, 15)
    halves.append(window.stop())
    scout.alive()
    now = json.loads(turn.stage.tell("code", *_code_columns(turn, kind)))
    # Only after all else: this shows a message and redraws the window.
    name = Path(scout.cursor()).name
    row = int(name.split("-")[1].split(".")[0])
    if name != material.held_item(kind, row):
        raise Invalid(f"the cursor is on {name}")
    if row in (0, material.HELD_FILES - 1):
        raise Invalid("the key was held until the last row")
    moved = row - start if key == "j" else start - row
    if moved < 5:
        raise Invalid(f"the held key moved the cursor by {moved} rows only")
    data = {
        "rows": moved,
        # One for the press, one when the delay is over, and then one for each interval.
        "expected_rows": 2 + int((held_ms - options["repeat_delay"]) * options["repeat_rate"] / 1000),
        "held_ns": result["released"] - result["pressed"],
        "hold": halves[0],
        "settle": halves[1],
        "rested": rested,
        "frames": result["frames"],
        "released": result["released"],
    }
    if preview:
        data["preview"] = _final_preview(result, row, now) | _passed_previews(result, start, row)
    return data, [] if rested else ["scout was still busy 15 s after the key went up"]


def _passed_previews(result: dict[str, Any], start: int, end: int) -> dict[str, Any]:
    """Which files' previews came by while the key was down, in their order, with when each came. That of the file where the
    hold began was there already, and that of the last one belongs to the end."""
    came = [[number, (read - result["pressed"]) / 1e6] for _, read, number in result["passing"] if number is not None]
    between = range(min(start, end), max(start, end) + 1)
    seen = {number for number, _ in came} - {start, end}
    return {"came": came, "on_the_way": len(seen & set(between)), "from_elsewhere": sorted(seen - set(between))}


def hold(turn: Turn) -> None:
    """A key really held down: one press, the program's own repeats, one release. What was put off until the release counts
    too, in a segment of its own. Without previews it is the same work for any kind of file, so one kind is enough."""
    if turn.binary.label == FLOOR:
        return _hold_floor(turn)
    for kind in material.HELD:
        folder = turn.files / "held" / kind
        scout = Scout(turn.stage, turn.binary, folder / material.held_item(kind, START_ROWS["j"]))
        try:
            scout.wait_shown()
            scout.warm_up(3.5)
            _practise(turn, scout)
            for preview in ("preview", "plain") if kind == PLAIN_KIND else ("preview",):
                if preview == "plain":
                    _hide_preview(turn, 500)
                for key, start in START_ROWS.items():
                    turn.stage.keys("gg" if key == "j" else "G")
                    turn.stage.keys(key * (start if key == "j" else material.HELD_FILES - 1 - start), settle=400)
                    scout.expect(folder / material.held_item(kind, start))
                    # The message about the copied path goes away by itself, which must not happen while the key is held.
                    turn.stage.keys("-k", "Escape", settle=300)
                    data, problems = _held_rows(turn, scout, kind, key, preview == "preview")
                    turn.emit(f"{kind}-{key}-{preview}", data, scout.backend(), problems)
        finally:
            scout.close()


def _hold_floor(turn: Turn) -> None:
    """The reference program draws a barcode as soon as the key goes up, or after a delay of known length."""
    subject = Floor(turn.stage, turn.binary)
    try:
        samples: dict[int, list[dict[str, Any]]] = {delay: [] for delay in DELAYS}
        number = 0
        for _ in range(turn.options["delay_samples"]):
            for delay in turn.random.sample(DELAYS, len(DELAYS)):
                subject.set_delay(delay)
                result = _hold(turn, FLOOR, "l", 100, 100, lambda: None) | {"quiet_ms": 100}
                number += 1
                shown = _final_preview(result, number, result["frames"][-1][2])
                if shown["failure"]:
                    raise Invalid(f"the reference program: {shown['failure']}")
                [(arrived, drawn)] = subject.stamps(1)
                stamps = {"key_arrived": (arrived - result["released"]) / 1e6, "handed_over": (drawn - result["released"]) / 1e6}
                samples[delay].append({"visible": shown["visible"], "shared": False} | stamps)
        for delay, found in samples.items():
            turn.emit(f"delay-{delay}", {"samples": found}, subject.backend())
    finally:
        subject.close()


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


Subject = Scout | Floor


def _subject(turn: Turn) -> Subject:
    """A scout that has settled, on a row with room above and below, or the reference program, which starts there too."""
    if turn.binary.label == FLOOR:
        return Floor(turn.stage, turn.binary)
    scout = Scout(turn.stage, turn.binary, turn.files / "small" / material.item(5))
    try:
        scout.wait_shown()
        scout.warm_up(3.5)
        _practise(turn, scout)
    except BaseException:
        scout.close()
        raise
    return scout


class Follower:
    """Knows where the cursor row is on screen, and when keys brought it to where they lead."""

    def __init__(self, turn: Turn, subject: Subject) -> None:
        self.turn, self.subject = turn, subject
        self.row, self.pitch = 5, 0
        # One step there and back tells how high a row is. Every later key has to move the row by just that.
        there, back = self._send("j", 33_333, (0, 0)), self._send("k", 33_333, (0, 0))
        self.pitch = (there["frames"] or [[0, 0, 0]])[-1][2] - there["start"]
        if self.pitch < 10 or back["frames"][-1][2] != there["start"]:
            raise Invalid(f"j moved the cursor row by {self.pitch} pixels, and k did not take it back")

    def _send(self, keys: str, interval_us: int, held: tuple[int, int]) -> dict[str, Any]:
        result = json.loads(self.turn.stage.tell("rows", "strip", CURSOR_ROW, interval_us, 60, 4000, *held, keys))
        result["stamps"] = self.subject.stamps(len(keys)) if isinstance(self.subject, Floor) else []
        return result

    def send(self, keys: str, interval_us: int = 33_333, held: tuple[int, int] = (0, 0)) -> list[dict[str, Any]]:
        """Types only `j` or only `k`. A key counts as visible with the first picture that has the cursor on its row or
        beyond, since a program may take several keys into one picture."""
        result = self._send(keys, interval_us, held)
        way = 1 if keys[0] == "j" else -1
        self.row += way * len(keys)
        samples: list[dict[str, Any]] = []
        for i, pressed in enumerate(result["pressed"]):
            goal = result["start"] + way * self.pitch * (i + 1)
            found = next((n for n, (_, _, y) in enumerate(result["frames"]) if y is not None and (y - goal) * way >= -1), None)
            sample: dict[str, Any] = {"key": keys[i], "picture": found, "visible": None}
            if found is not None:
                committed, read, _ = result["frames"][found]
                sample["visible"] = {"committed": (committed - pressed) / 1e6, "read": (read - pressed) / 1e6}
            if result["stamps"]:
                arrived, drawn = result["stamps"][i]
                sample |= {"key_arrived": (arrived - pressed) / 1e6, "handed_over": (drawn - pressed) / 1e6}
            if held[0]:
                sample["held_for"] = (result["resumed"] - pressed) / 1e6
            samples.append(sample)
        for sample, following in zip(samples, [*samples[1:], None]):
            sample["shared"] = bool(following) and following["picture"] == sample["picture"]
        if result["frames"] and result["frames"][-1][2] != result["start"] + way * self.pitch * len(keys):
            raise Invalid("the cursor row ended elsewhere than the keys lead")
        return samples

    def finish(self, case: str, samples: list[dict[str, Any]]) -> None:
        if isinstance(self.subject, Scout):
            self.subject.expect(self.turn.files / "small" / material.item(self.row))
        missing = sum(s["visible"] is None for s in samples)
        problems = [f"{missing} keys moved nothing"] if missing else []
        self.turn.emit(case, {"row_pixels": self.pitch, "samples": samples}, self.subject.backend(), problems)


def latency(turn: Turn) -> None:
    """One key at a time, at uneven times."""
    subject = _subject(turn)
    try:
        follower = Follower(turn, subject)
        samples = []
        for _ in range(turn.options["latency_samples"]):
            key = "j" if follower.row < 8 else "k" if follower.row > 22 else turn.random.choice("jk")
            time.sleep(turn.random.uniform(0, 0.12))
            samples += follower.send(key)
        follower.finish("key-to-row", samples)
    finally:
        subject.close()


def held(turn: Turn) -> None:
    """As with a key held down: 30 keys a second, 20 rows down and up again, without scrolling. Every key is sent, since a
    program that repeats a held key by itself leaves no trace of when it did."""
    subject = _subject(turn)
    try:
        follower = Follower(turn, subject)
        samples = []
        for keys in ("j" * 20, "k" * 20) * 2:
            time.sleep(turn.random.uniform(0.05, 0.15))
            samples += follower.send(keys)
        follower.finish("held-key", samples)
    finally:
        subject.close()


DELAYS = (0, 5, 10, 25)


def validate(turn: Turn) -> None:
    """Shows that the clock sees a delay. The reference program waits before it draws. Scout is stopped with SIGSTOP just
    before the key, and goes on after the delay. All delays take turns, so load falls on each alike."""
    subject = _subject(turn)
    try:
        follower = Follower(turn, subject)
        samples: dict[int, list[dict[str, Any]]] = {delay: [] for delay in DELAYS}
        for _ in range(turn.options["delay_samples"]):
            for delay in turn.random.sample(DELAYS, len(DELAYS)):
                stop = (0, 0)
                if isinstance(subject, Floor):
                    subject.set_delay(delay)
                elif delay:
                    stop = (subject.pid, delay)
                time.sleep(turn.random.uniform(0, 0.05))
                samples[delay] += follower.send("j" if follower.row <= 12 else "k", held=stop)
        for delay, found in samples.items():
            follower.finish(f"delay-{delay}", found)
    finally:
        subject.close()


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
            window = probe.Window(scout.pid, turn.stage.sway)
            result = _times(turn.stage, ["j"], 700, 20000, awaited=awaited)
            counted = window.stop()
            # Which threads worked, and which had to wait for a processor, explains a slow one.
            counted["threads"] = [t for t in counted["threads"] if t["cpu_ns"] + t["waiting_ns"] > 1_000_000]
            shown = finished(result, "preview")
            problems = [] if shown else ["the preview did not change"]
            if kind not in material.MARKED and (changed := turn.stage.count("differing", "rest", "preview")) < 4000:
                problems.append(f"only {changed} pixels of the preview changed")
            pictures = [{"read": (p["read"] - result["pressed"]) / 1e6, "left": p["left"]["preview"]} for p in result["pictures"]]
            turn.stage.screenshot(f"preview-{turn.binary.label}-{kind}")
            scout.expect(folder / names[2 * i + 1])
            turn.emit(kind, {"finished": shown, "pictures": pictures, "window": counted}, scout.backend(), problems)
            if i + 1 < len(material.SUFFIXES):
                turn.stage.keys("j", settle=300)
    finally:
        scout.close()


def images(turn: Turn) -> None:
    """Through a folder of pictures: slowly enough to see each, then at the rate of a held key."""
    folder, half = turn.files / "images", material.IMAGES // 2 - 1
    scout = Scout(turn.stage, turn.binary, folder / material.image(0))
    try:
        scout.wait_shown()
        scout.warm_up(3.5)
        for i, (case, interval) in enumerate((("one-by-one", 400_000), ("held", 33_333)), 1):
            result = _walk(turn, scout, ["j" * half], interval)
            marked = turn.stage.count("colored", "preview", material.MARK, 60)
            scout.expect(folder / material.image(half * i))
            turn.emit(
                case,
                result,
                scout.backend(),
                [] if marked >= 4000 else [f"only {marked} pixels of the mark: no picture is shown"],
            )
    finally:
        scout.close()


def gif(turn: Turn) -> None:
    """Without a key, while a GIF of 20 pictures a second plays. Afterwards its pictures are counted on screen."""
    scout = Scout(turn.stage, turn.binary, turn.files / "moving" / material.GIF)
    try:
        scout.wait_shown(still=False)
        scout.warm_up(5, rest=False)
        window = probe.Window(scout.pid, turn.stage.sway, turn.options["instructions"])
        time.sleep(turn.options["idle_seconds"])
        counted = window.stop()
        shown = turn.stage.count("changes", "dot", 2000) / 2
        scout.expect(turn.files / "moving" / material.GIF)
        problems = [] if shown >= 10 else [f"only {shown} pictures a second"]
        turn.emit("playing", {"window": counted, "pictures_per_second": shown}, scout.backend(), problems)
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
    with Portal(turn.stage.home / "portal", turn.binary.path, turn.binary.environment) as portal:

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
    seconds: int  # for one program, about
    fine: bool = False  # times pictures, so the output runs at the high rate
    floor: bool = False  # also measures the reference program
    floor_cases: tuple[str, ...] = ()  # the reference program's, where they aren't the same


def _walks(folder: str) -> Part:
    return Part(navigation(folder), tuple(f"{folder}-{rate}-{p}" for p in ("preview", "plain") for rate in RATES), 21)


def parts(starts: int) -> dict[str, Part]:
    return {
        "validate": Part(validate, tuple(f"delay-{d}" for d in DELAYS), 22, fine=True, floor=True),
        "latency": Part(latency, ("key-to-row",), 18, fine=True, floor=True),
        "held": Part(held, ("held-key",), 13, fine=True, floor=True),
        "hold": Part(
            hold,
            HOLD_CASES,
            76,
            fine=True,
            floor=True,
            floor_cases=tuple(f"delay-{d}" for d in DELAYS),
        ),
        "idle": Part(idle, ("idle",), 12),
        "nav-small": _walks("small"),
        "nav-medium": _walks("medium"),
        "nav-large": _walks("large"),
        "browse": Part(browse, ("browse",), 13),
        "edges": Part(edges, tuple(f"{e}-{p}" for p in ("preview", "plain") for e in ("top", "bottom")), 22),
        "startup": Part(startup, tuple(f"start-{i}" for i in range(starts)), 8, fine=True),
        "previews": Part(previews, tuple(material.SUFFIXES), 16, fine=True),
        "images": Part(images, ("one-by-one", "held"), 15),
        "gif": Part(gif, ("playing",), 15),
        "memory": Part(memory, ("rounds",), 48),
        "chooser": Part(chooser, ("running", "on-demand"), 8, fine=True),
    }
