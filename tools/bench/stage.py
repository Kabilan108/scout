"""The private compositor, the keyboard, and scout in front of it. Runs under with-sway.sh."""

import hashlib
import json
import os
import select
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import probe

# Catppuccin Mocha, which every scout calls "dark": the window, and the row under the cursor.
THEME, BASE, CURSOR_ROW = "dark", "1e1e2e", "313244"
# So few pixels may still differ when an area counts as finished: letters drawn by the CPU and the GPU are not identical.
NOISE = 40


class Invalid(Exception):
    """A step did not reach the state it is meant to measure."""


def areas(width: int, height: int) -> dict[str, tuple[int, int, int, int]]:
    """Parts of the window. The columns take 14%, 36% and 50% of it. The first two are inside the middle column and the
    preview, away from borders and the scroll bar. The strip is where a row has neither its name nor its size. The dot
    is in the middle of the preview, and its strip says from where to where a barcode may be."""
    left, right = round(width * 0.1406), width // 2
    return {
        "list": (left + 4, 34, right - left - 20, height - 70),
        "preview": (right + 4, 34, width - right - 8, height - 70),
        "strip": (left + (right - left) * 3 // 5, 34, 4, height - 70),
        "dot": ((right + width) // 2 - 8, height // 2 - 8, 16, 16),
        "preview-strip": (right, 34, 0, height - 70),
    }


@dataclass(frozen=True)
class Binary:
    label: str
    path: Path
    version: str
    # What Rune may draw with: `cpu` for nothing else, `gpu` for its own switch, which then has to happen, or `auto` for
    # the switch without a demand.
    renderer: str = "auto"

    @property
    def environment(self) -> dict[str, str]:
        """Rune says with RUNE_GPU_LOG what it draws with. Qt ignores both variables."""
        environment = {k: v for k, v in os.environ.items() if k != "RUNE_CPU_FIRST"} | {"RUNE_GPU_LOG": "1"}
        return environment | ({"RUNE_CPU_FIRST": "only"} if self.renderer == "cpu" else {})

    @property
    def record(self) -> dict[str, str]:
        store = self.path.parent.parent
        return {
            "label": self.label,
            "store_path": str(store),
            "version": self.version,
            "commit": self.version.rpartition("(")[2].rstrip(")"),
            "renderer_asked": self.renderer,
        }


def config_text() -> str:
    return "\n".join(
        [f"set theme {THEME}", 'set font "DejaVu Sans"', "set font-size 11", "set preview true"]
        + ["set hidden false", "set dirs-first true", "set reverse false", "set sort name", "set line-numbers true", ""]
    )


def typed(*parts: str) -> list[str]:
    """Arguments for the keyboard. Neighbouring texts become one, since it would type a space between two."""
    arguments: list[str] = []
    after_text = False
    rest = iter(parts)
    for part in rest:
        if part.startswith("-"):
            arguments += [part, next(rest)]
            after_text = False
        elif after_text:
            arguments[-1] += part
        else:
            arguments.append(part)
            after_text = True
    return arguments


def key_count(arguments: list[str]) -> int:
    """How many keys that is, without modifiers."""
    pairs = zip(["", *arguments], arguments)
    return sum(1 if before == "-k" else 0 if before.startswith("-") or a.startswith("-") else len(a) for before, a in pairs)


class Stage:
    def __init__(self, options: dict[str, Any]) -> None:
        self.options = options
        self.home = Path(os.environ["SCOUT_HARNESS_DIR"])
        self.out = Path(os.environ["OUT"])
        self.sway = int(os.environ["SWAY_PID"])
        self.commands = os.fdopen(8, "w", buffering=1)
        self.answers = 9
        self.unread = b""
        output = f"output HEADLESS-1 mode {options['size']}@{options['refresh']}Hz scale {options['scale']}"
        subprocess.run(["swaymsg", "--", output], check=True, stdout=subprocess.DEVNULL)
        self.output = self._output()
        # Programs repeat a held key by themselves, at the pace that the compositor names.
        for setting in (f"repeat_delay {options['repeat_delay']}", f"repeat_rate {options['repeat_rate']}"):
            subprocess.run(["swaymsg", "--", f"input * {setting}"], check=True, stdout=subprocess.DEVNULL)
        scale = options["scale"]
        self.areas = areas(*(round(int(v) / scale) for v in options["size"].split("x")))
        for name, area in self.areas.items():
            # Whole pictures are in pixels, and parts of the screen are asked for in logical ones.
            self.tell("area", name, *(area if name in ("strip", "dot", "preview-strip") else [round(v * scale) for v in area]))
        self.tell("settle", 200, 8000)

    def _output(self) -> dict[str, Any]:
        outputs = json.loads(subprocess.run(["swaymsg", "-rt", "get_outputs"], check=True, capture_output=True).stdout)
        mode = outputs[0]["current_mode"]
        renderer = next(
            (
                line.split("GL renderer: ")[1]
                for line in (self.home / "run/sway.log").read_text().splitlines()
                if "GL renderer: " in line
            ),
            "pixman",
        )
        return {
            "width": mode["width"],
            "height": mode["height"],
            "refresh_hz": mode["refresh"] / 1000,
            "scale": outputs[0]["scale"],
            "compositor_draws_with": renderer,
        }

    def answer(self, limit: float = 60) -> str:
        until = time.monotonic() + limit
        while b"\n" not in self.unread:
            if not select.select([self.answers], [], [], max(0, until - time.monotonic()))[0]:
                raise RuntimeError("harness-input does not answer")
            chunk = os.read(self.answers, 65536)
            if not chunk:
                raise RuntimeError("harness-input ended")
            self.unread += chunk
        line, _, self.unread = self.unread.partition(b"\n")
        state, _, text = line.decode().partition("\t")
        if state != "ok":
            raise Invalid(text)
        return text

    def tell(self, *fields: object) -> str:
        self.commands.write("\t".join(map(str, fields)) + "\n")
        return self.answer()

    def keys(self, *arguments: str, settle: int = 150) -> None:
        """Types, whatever the screen does, then waits until it holds still."""
        self.tell("keys", "any", settle, 8000, *arguments)

    def count(self, *fields: object) -> int:
        return int(self.tell(*fields))

    def screenshot(self, name: str) -> str:
        path = self.out / f"{name}.png"
        subprocess.run(["grim", str(path)], check=True)
        return str(path)


class Scout:
    """One scout process with a state of its own."""

    # What each program draws with once it has settled, as `learn_renderer` found.
    settles_on: dict[str, str] = {}

    def __init__(self, stage: Stage, binary: Binary, target: Path, *arguments: str) -> None:
        self.stage, self.binary = stage, binary
        prepare_config()
        self.stderr = stage.out / "bench.stderr"
        with self.stderr.open("w") as log:
            self.started = time.monotonic_ns()
            self.process = subprocess.Popen(
                [binary.path, *arguments, target], stdout=log, stderr=log, stdin=subprocess.DEVNULL, env=binary.environment
            )
        self.pid = self.process.pid
        self.nudged = False

    def wait_shown(self, still: bool = True) -> None:
        """Until the listing is there with its cursor, which takes a while in a large folder. A program may open a file far
        down without scrolling to it. Two keys then bring the cursor into view, and the result says so."""
        self.stage.tell("change", 250 if still else 0, 16000)
        until = time.monotonic() + 10
        while True:
            try:
                return self.check_theme()
            except Invalid:
                if time.monotonic() > until:
                    if self.nudged:
                        raise
                    self.stage.screenshot(f"cursor-off-screen-{self.binary.label}")
                    self.nudged, until = True, time.monotonic() + 2
                    self.stage.keys("jk")
                time.sleep(0.1)

    def warm_up(self, seconds: float, rest: bool = True) -> dict[str, Any]:
        """At least `seconds` from the start, until the process draws with what it settles on, and until it rests."""
        time.sleep(max(0, self.started / 1e9 + seconds - time.monotonic()))
        at_first = probe.cpu_ns(self.pid)
        until = time.monotonic() + 30
        while not ((not rest or probe.drain(self.pid)) and self.backend()["used"] == self.settles_on[self.binary.label]):
            time.sleep(0 if rest else 0.1)
            if time.monotonic() > until:
                raise Invalid(f"scout never came to rest after the start, or stayed on {self.backend()['used']}")
        rested = time.monotonic_ns() - self.started
        return {"seconds": seconds, "cpu_ns": at_first, "rested_after_ns": rested, "cpu_until_rest_ns": probe.cpu_ns(self.pid)}

    def learn_renderer(self) -> str:
        """Rune starts on the CPU and may change to the GPU seconds later. This waits until it draws with what was asked
        for, or gives it 10 seconds if nothing was. Every measurement then waits for the same."""
        asked = self.binary.renderer
        until = time.monotonic() + (10 if asked == "auto" else 25)
        while (asked == "auto" or self.backend()["used"] != asked) and time.monotonic() < until:
            time.sleep(0.2)
        probe.drain(self.pid, 20)
        self.settles_on[self.binary.label] = self.backend()["used"] if asked == "auto" else asked
        return self.settles_on[self.binary.label]

    def check_theme(self) -> None:
        """The window has to be in the theme that was set: the background fills the list and the cursor row shows."""
        base = self.stage.count("colored", "list", BASE, 2)
        row = self.stage.count("colored", "list", CURSOR_ROW, 2)
        total = self.stage.areas["list"][2] * self.stage.areas["list"][3] * self.stage.options["scale"] ** 2
        if base < total * 0.6 or not total * 0.005 < row < total * 0.1:
            raise Invalid(f"not the {THEME} theme: {base} background and {row} cursor pixels of {total:.0f}")

    def backend(self) -> dict[str, Any]:
        return probe.backend(self.pid, self.stderr.read_text(errors="replace"))

    def cursor(self) -> str:
        """The path under the cursor, as scout itself copies it."""
        subprocess.run(["wl-copy", "--clear"], check=True)
        self.stage.tell("pace", 20_000, "yp")
        until = time.monotonic() + 5
        while time.monotonic() < until:
            shown = subprocess.run(["wl-paste", "--no-newline"], capture_output=True, text=True)
            if shown.returncode == 0 and shown.stdout:
                return shown.stdout
            time.sleep(0.02)
        raise Invalid("scout copied no path")

    def expect(self, path: Path) -> None:
        if (found := self.cursor()) != str(path):
            raise Invalid(f"the cursor is on {Path(found).name}, not on {path.name}")

    def explain(self) -> Path:
        """Writes down what every thread is doing, for a program that hangs."""
        path = self.stage.out / f"hang-{self.binary.label}-{self.pid}.txt"
        tasks = sorted(Path(f"/proc/{self.pid}/task").glob("*"))
        lines = [
            f"{(t / 'comm').read_text().strip()}: {(t / 'wchan').read_text()} {(t / 'stat').read_text().strip()}" for t in tasks
        ]
        path.write_text("\n".join([*lines, self.stderr.read_text(errors="replace")]))
        return path

    def alive(self) -> None:
        if self.process.poll() is not None:
            raise Invalid(f"scout ended with {self.process.returncode}")

    def quit(self) -> None:
        """Leaves as a user would, so that the graphics driver can save its shader cache."""
        self.stage.tell("pace", 20_000, "-M", "ctrl", "q", "-m", "ctrl")
        self.process.wait(30)
        self.stage.tell("settle", 150, 8000)

    def close(self) -> None:
        """Ends the process. Not timed, and Ctrl-q would first save state. A failure leaves a picture."""
        if sys.exception():
            self.stage.screenshot("failure")
        self.process.kill()
        self.process.wait()
        self.stage.tell("settle", 150, 8000)


class Floor:
    """The reference program in the place of a scout: it only marks the next row. Its latency is what measuring costs."""

    DELAYS = {0: "0", 5: "1", 10: "2", 25: "3"}

    def __init__(self, stage: Stage, binary: Binary) -> None:
        self.stage, self.binary = stage, binary
        self.process = subprocess.Popen([binary.path, "--control"], stdout=subprocess.PIPE, stdin=subprocess.DEVNULL, text=True)
        self.pid = self.process.pid
        stage.tell("change", 250, 8000)

    def set_delay(self, milliseconds: int) -> None:
        self.stage.tell("pace", 20_000, self.DELAYS[milliseconds])

    def stamps(self, count: int) -> list[tuple[int, int]]:
        """When each of the last keys came, or went up, and when its picture had been handed over."""
        assert self.process.stdout
        return [(int(a), int(b)) for a, b in (self.process.stdout.readline().split() for _ in range(count))]

    def backend(self) -> dict[str, Any]:
        return probe.backend(self.pid, "")

    def close(self) -> None:
        self.process.kill()
        self.process.wait()
        self.stage.tell("settle", 150, 8000)


def prepare_config() -> str:
    """Fresh config and state, so that no run sees what an earlier one left. Returns the config's hash."""
    shutil.rmtree(Path(os.environ["XDG_STATE_HOME"]) / "scout", ignore_errors=True)
    folder = Path(os.environ["XDG_CONFIG_HOME"]) / "scout"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "scout.conf").write_text(config_text())
    return hashlib.sha256(config_text().encode()).hexdigest()
