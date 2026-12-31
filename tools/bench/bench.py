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


def arguments() -> argparse.Namespace:
    names = list(parts.parts({"timing_refresh": 0, "starts": 0}))
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binaries", nargs="+", metavar="LABEL=PATH", help="a scout program, such as qt=ref/qt/bin/scout")
    parser.add_argument("--parts", default=",".join(names), help=f"which to run, with commas: {', '.join(names)}")
    parser.add_argument("--repeats", type=int, default=7)
    parser.add_argument("--dir", type=Path, required=True, help="where the files to browse and the raw data go")
    parser.add_argument("--renderer", choices=("gpu", "cpu"), default="gpu", help="what sway and Rune may draw with")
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
    parser.add_argument("--late-ms", type=float, default=20, help="a paced run with a key later than this is invalid")
    parser.add_argument("--starts", type=int, default=3, help="starts per repeat")
    chosen = parser.parse_args()
    if unknown := set(chosen.parts.split(",")) - set(names):
        parser.error(f"no part {', '.join(sorted(unknown))}")
    return chosen


def identify(argument: str) -> Binary:
    label, _, path = argument.partition("=")
    if not path:
        raise SystemExit(f"{argument}: LABEL=PATH is needed")
    program = Path(path).resolve(strict=True)
    version = subprocess.run(
        [program, "--version"], check=True, capture_output=True, text=True, env=os.environ | {"QT_QPA_PLATFORM": "offscreen"}
    )
    return Binary(label, program, version.stdout.strip())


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
    scout.wait_shown()
    print(f"warmed up {binary.label}: settled on the {scout.learn_renderer()}", flush=True)
    scout.quit()


def run_part(name: str, options: dict[str, Any], binaries: list[Binary], files: Path, raw: Path) -> None:
    """Inside the private sway."""
    part = parts.parts(options)[name]
    stage = Stage(options | {"refresh": part.refresh})
    context = {
        "part": name,
        "renderer_requested": options["renderer"],
        "output": stage.output,
        "machine": probe.machine(),
        "config": config_text(),
        "config_sha256": hashlib.sha256(config_text().encode()).hexdigest(),
        "options": options,
    }
    for binary in binaries:
        _prime(stage, binary, files)
    with raw.open("a") as out:
        for repeat, position, binary in turns(binaries, options["repeats"], options["seed"]):
            missing = list(part.cases)
            # The same pauses and directions for every program in a repeat.
            pauses = random.Random(f"{options['seed']}-{name}-{repeat}")
            began = {"time": datetime.now(UTC).isoformat(), "load_before": os.getloadavg()}

            def emit(
                case: str, data: dict[str, Any], backend: dict[str, Any] | None = None, problems: list[str] | None = None
            ) -> None:
                missing.remove(case)
                problems = list(problems or [])
                # A start is over before Rune changes its renderer, and the service's was not looked at before.
                if backend and name not in ("startup", "chooser") and not case.startswith("control"):
                    if backend["used"] != (settled := Scout.settles_on[binary.label]):
                        problems.append(f"it drew with the {backend['used']}, not the {settled}")
                record = context | began | {"case": case, "repeat": repeat, "position": position, "binary": binary.record}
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
            except (Invalid, OSError, RuntimeError, subprocess.SubprocessError) as error:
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
        binaries = [Binary(b[0], Path(b[1]), b[2]) for b in inner["binaries"]]
        run_part(inner["part"], inner["options"], binaries, Path(inner["files"]), Path(inner["raw"]))
        return 0
    chosen = arguments()
    root = chosen.dir.resolve()
    root.mkdir(parents=True, exist_ok=True)
    home = root / "home"
    (home / "shaders").mkdir(parents=True, exist_ok=True)
    binaries = [identify(b) for b in chosen.binaries]
    if len({b.label for b in binaries}) != len(binaries):
        raise SystemExit("two programs have the same label")
    material.build(root / "files")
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
    options = {k: v for k, v in vars(chosen).items() if k not in ("binaries", "parts", "dir", "alone")}
    failed = 0
    for part in chosen.parts.split(","):
        task = {"part": part, "options": options, "files": str((root / "files").resolve()), "raw": str(raw / f"{part}.jsonl")}
        task["binaries"] = [(b.label, str(b.path), b.version) for b in binaries]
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
