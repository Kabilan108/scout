#!/usr/bin/env python3
"""Compares scout programs. See README.md.

It only measures and writes down: one line of JSON per result, with everything needed to judge it. report.py does the sums."""

import argparse
import hashlib
import json
import os
import random
import subprocess
import sys
import time
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import material
import parts
import probe
from stage import Binary, Invalid, Scout, Stage, config_text

HERE = Path(__file__).resolve().parent


# Of the raw data. report.py reads only its own.
FORMAT = 4
NVIDIA = "/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json"


def nvidia_driver() -> str:
    """On a machine with an NVIDIA card, only its Vulkan driver: the loader would try those of all other cards too."""
    return NVIDIA if Path("/dev/nvidia0").exists() and Path(NVIDIA).exists() else ""


def arguments() -> argparse.Namespace:
    names = list(parts.parts(starts=0))
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "binaries",
        nargs="+",
        metavar="LABEL=PATH[@cpu|@gpu]",
        help="a scout program, such as qt=ref/qt/bin/scout. After @, what Rune has to draw with",
    )
    parser.add_argument("--parts", default=",".join(names), help=f"which to run, with commas: {', '.join(names)}")
    parser.add_argument("--repeats", type=int, default=7)
    parser.add_argument("--dir", type=Path, required=True, help="where the files to browse and the raw data go")
    parser.add_argument("--renderer", choices=("gpu", "cpu"), default="gpu", help="what sway draws with, for all programs alike")
    parser.add_argument("--size", default="1280x800", help="of the output in pixels, such as 2560x1440")
    parser.add_argument(
        "--vk-driver", default=os.environ.get("VK_DRIVER_FILES") or nvidia_driver(), help="VK_DRIVER_FILES for all programs"
    )
    parser.add_argument("--hold-seconds", type=int, default=480, help="how long one hold of --alone should last at most")
    parser.add_argument("--delay-samples", type=int, default=12, help="keys per delay and repeat, in the validate part")
    parser.add_argument("--scale", type=float, default=1)
    parser.add_argument("--timing-refresh", type=int, default=500, help="refresh rate in Hz for the parts that time pictures")
    parser.add_argument(
        "--alone",
        type=Path,
        default=os.environ.get("SCOUT_BENCH_ALONE"),
        help="a program that runs a command once the machine is free; each part takes it anew",
    )
    parser.add_argument("--seed", type=int, default=1, help="for the order of programs and the pauses between keys")
    parser.add_argument("--latency-samples", type=int, default=45, help="keys per repeat")
    parser.add_argument("--memory-rounds", type=int, default=20)
    parser.add_argument("--idle-seconds", type=float, default=5)
    parser.add_argument("--hold-ms", type=int, default=2500, help="how long the hold part holds a key down")
    parser.add_argument("--repeat-delay", type=int, default=400, help="ms until a held key repeats")
    parser.add_argument("--repeat-rate", type=int, default=30, help="repeats of a held key per second")
    parser.add_argument("--late-ms", type=float, default=20, help="a paced run with a key later than this is invalid")
    parser.add_argument("--starts", type=int, default=3, help="starts per repeat")
    chosen = parser.parse_args()
    if unknown := set(chosen.parts.split(",")) - set(names):
        parser.error(f"no part {', '.join(sorted(unknown))}")
    return chosen


def identify(argument: str) -> Binary:
    label, _, rest = argument.partition("=")
    path, _, renderer = rest.partition("@")
    if not path or renderer not in ("", "cpu", "gpu") or label == parts.FLOOR:
        raise SystemExit(
            f"{argument}: LABEL=PATH, LABEL=PATH@cpu or LABEL=PATH@gpu is needed, and a label other than {parts.FLOOR}"
        )
    program = Path(path).resolve(strict=True)
    version = subprocess.run(
        [program, "--version"], check=True, capture_output=True, text=True, env=os.environ | {"QT_QPA_PLATFORM": "offscreen"}
    )
    return Binary(label, program, version.stdout.strip(), renderer or "auto")


def turns(binaries: list[Binary], repeats: int, seed: int) -> list[tuple[int, int, Binary]]:
    """Every program once per repeat, in a new order each time."""
    order = random.Random(seed)
    result = []
    for repeat in range(repeats):
        shuffled = order.sample(binaries, len(binaries))
        result += [(repeat, position, binary) for position, binary in enumerate(shuffled)]
    return result


def _prime(stage: Stage, binary: Binary, files: Path) -> None:
    """One start before the measured ones, so that files, libraries and compiled shaders are warm for all of them."""
    scout = Scout(stage, binary, files / "small" / material.item(3))
    try:
        scout.wait_shown()
    except Invalid as error:
        # Once is enough to know of it, and no reason to lose every other result.
        picture = Path(stage.screenshot(f"no-window-{binary.label}"))
        print(f"NO WINDOW: {binary.label}: {error}; see {picture} and {scout.explain()}", flush=True)
        scout.close()
        scout = Scout(stage, binary, files / "small" / material.item(3))
        scout.wait_shown()
    print(f"warmed up {binary.label}: settled on the {scout.learn_renderer()}", flush=True)
    scout.quit()


def batches(repeats: int, turn_seconds: int, programs: int, hold_seconds: int) -> list[list[int]]:
    """Which repeats go into one hold of the machine, after a warm-up of about 15 seconds per program."""
    fit = max(1, (hold_seconds - 15 * programs) // (turn_seconds * programs))
    return [list(range(repeats))[start : start + fit] for start in range(0, repeats, fit)]


def run_part(name: str, options: dict[str, Any], binaries: list[Binary], files: Path, raw: Path, repeats: list[int]) -> None:
    """Inside the private sway."""
    part = parts.parts(options["starts"])[name]
    stage = Stage(options | {"refresh": options["timing_refresh"] if part.fine else 60})
    context = {
        "format": FORMAT,
        "part": name,
        "compositor_renderer": options["renderer"],
        "vk_driver_files": os.environ.get("VK_DRIVER_FILES"),
        "output": stage.output,
        "machine": probe.machine(),
        "config": config_text(),
        "config_sha256": hashlib.sha256(config_text().encode()).hexdigest(),
        "options": options,
    }
    for binary in binaries:
        _prime(stage, binary, files)
    if part.floor:
        binaries = [*binaries, Binary(parts.FLOOR, Path(os.environ["SCOUT_HARNESS_INPUT"]), "")]
    with raw.open("a") as out:
        for repeat, position, binary in turns(binaries, options["repeats"], options["seed"]):
            if repeat not in repeats:
                continue
            missing = list(part.floor_cases if binary.label == parts.FLOOR and part.floor_cases else part.cases)
            # The same pauses and directions for every program in a repeat.
            pauses = random.Random(f"{options['seed']}-{name}-{repeat}")
            waited = probe.wait_for_disk()
            counters, case_began = [probe.machine_counters()], [time.monotonic()]
            began = {
                "disk_wait_s": round(waited, 1),
                "time": datetime.now(UTC).isoformat(),
                "load_before": os.getloadavg(),
                "gpu_busy_before": probe.gpu_busy_percent(),
            }

            def emit(
                case: str, data: dict[str, Any], backend: dict[str, Any] | None = None, problems: list[str] | None = None
            ) -> None:
                missing.remove(case)
                problems = list(problems or [])
                now, elapsed = probe.machine_counters(), time.monotonic() - case_began[0]
                during = {counter: count - counters[0][counter] for counter, count in now.items()}
                counters[0], case_began[0] = now, time.monotonic()
                if stall := probe.stood_still(during, elapsed):
                    problems.append(stall)
                # A start and a dialog are over before Rune changes to the GPU, but one that may not has to be on the CPU.
                early = name in ("startup", "chooser") and binary.renderer != "cpu"
                if backend and binary.label != parts.FLOOR and not early:
                    if backend["used"] != (settled := Scout.settles_on[binary.label]):
                        problems.append(f"it drew with the {backend['used']}, not the {settled}")
                record = context | began | {"case": case, "repeat": repeat, "position": position, "binary": binary.record}
                record |= {"machine_during": during}
                record |= {
                    "load_after": os.getloadavg(),
                    "backend": backend,
                    "valid": not problems,
                    "problems": problems,
                    "data": data,
                }
                out.write(json.dumps(record) + "\n")
                out.flush()

            began_at = time.monotonic()
            reason = ""
            try:
                part.run(parts.Turn(stage, binary, files, emit, pauses, options))
            except Exception as error:  # Whatever it is, the other programs still get their turns.
                reason = f"{type(error).__name__}: {error}"
                if (picture := stage.out / "failure.png").exists():
                    picture.rename(raw.with_name(f"invalid-{name}-{binary.label}-{repeat}.png"))
            for case in list(missing):
                emit(case, {}, None, [reason or "the part ended without this result"])
            print(
                f"{name} {repeat + 1}/{options['repeats']} {binary.label}: {time.monotonic() - began_at:.0f} s {reason}",
                flush=True,
            )


def main() -> int:
    if (task := os.environ.get("SCOUT_BENCH_TASK")) is not None:
        inner = json.loads(task)
        binaries = [Binary(b[0], Path(b[1]), *b[2:]) for b in inner["binaries"]]
        run_part(inner["part"], inner["options"], binaries, Path(inner["files"]), Path(inner["raw"]), inner["repeats"])
        return 0
    chosen = arguments()
    root = chosen.dir.resolve()
    root.mkdir(parents=True, exist_ok=True)
    home = root / "home"
    (home / "shaders").mkdir(parents=True, exist_ok=True)
    binaries = [identify(b) for b in chosen.binaries]
    if len({b.label for b in binaries}) != len(binaries):
        raise SystemExit("two programs have the same label")
    files = root / f"files-{material.VERSION}"
    material.build(files)
    if "SCOUT_HARNESS_INPUT" not in os.environ:
        built = subprocess.run(
            ["nix", "build", "-f", HERE.parent / "harness/input/default.nix", "--no-link", "--print-out-paths"],
            check=True,
            capture_output=True,
            text=True,
        )
        os.environ["SCOUT_HARNESS_INPUT"] = f"{built.stdout.strip()}/bin/harness-input"
    raw = root / "raw" / datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    raw.mkdir(parents=True)
    options = {
        k: v for k, v in vars(chosen).items() if k not in ("binaries", "parts", "dir", "alone", "vk_driver", "hold_seconds")
    }
    options["instructions"] = probe.can_count()
    if not options["instructions"]:
        print("perf can't count instructions here, so none are recorded", file=sys.stderr)
    failed = 0
    known = parts.parts(chosen.starts)
    for part in chosen.parts.split(","):
        programs = len(binaries) + known[part].floor
        for repeats in batches(chosen.repeats, known[part].seconds, programs, chosen.hold_seconds):
            task = {
                "part": part,
                "options": options,
                "files": str(files.resolve()),
                "raw": str(raw / f"{part}.jsonl"),
                "repeats": repeats,
            }
            task["binaries"] = [(b.label, str(b.path), b.version, b.renderer) for b in binaries]
            environment = os.environ | {
                "SCOUT_BENCH_TASK": json.dumps(task),
                "SCOUT_HARNESS_DIR": str(root / "harness"),
                "SCOUT_HARNESS_RENDERER": chosen.renderer,
                "HOME": str(home),
                # Compiled shaders outlive a part, as they do for a user. The harness empties XDG_CACHE_HOME.
                "__GL_SHADER_DISK_CACHE_PATH": str(home / "shaders"),
                "MESA_SHADER_CACHE_DIR": str(home / "shaders"),
                "FONTCONFIG_FILE": os.environ["SCOUT_BENCH_FONTS"],
            }
            if chosen.vk_driver:
                environment["VK_DRIVER_FILES"] = chosen.vk_driver
            # Packaged programs bring their own, and those of the dev shell belong to another Qt.
            environment.pop("QT_PLUGIN_PATH", None)
            command = [HERE / "with-sway.sh", sys.executable, HERE / "bench.py"]
            ended = subprocess.run([chosen.alone, *command] if chosen.alone else command, env=environment)
            if ended.returncode:
                failed = 1
                print(f"{part} ended with {ended.returncode}", file=sys.stderr)
    print(f"raw data: {raw}\nreport:   python3 {HERE / 'report.py'} {raw}")
    return failed


if __name__ == "__main__":
    sys.exit(main())
