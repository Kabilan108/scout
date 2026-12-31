"""What the kernel says about a process and the machine."""

import os
import platform
import threading
import time
from pathlib import Path
from typing import Any

TICK_MS = 1000 / os.sysconf("SC_CLK_TCK")


def cpu_ns(pid: int) -> int:
    """Processor time of all threads of a process, exited ones too, from its CPU clock."""
    process_clock = (~pid << 3) | 2  # what clock_getcpuclockid(3) returns
    return time.clock_gettime_ns(process_clock)


def children_cpu_ms(pid: int) -> float:
    """Processor time of helper programs that have ended, in steps of 10 ms."""
    fields = Path(f"/proc/{pid}/stat").read_text().rpartition(")")[2].split()
    return (int(fields[13]) + int(fields[14])) * TICK_MS


def threads(pid: int) -> dict[str, dict[str, Any]]:
    found = {}
    for task in Path(f"/proc/{pid}/task").iterdir():
        try:
            status = dict(line.split(":", 1) for line in (task / "status").read_text().splitlines())
            on_cpu = int((task / "schedstat").read_text().split()[0])
        except (FileNotFoundError, ProcessLookupError):
            continue
        found[task.name] = {
            "name": status["Name"].strip(),
            "voluntary": int(status["voluntary_ctxt_switches"]),
            "involuntary": int(status["nonvoluntary_ctxt_switches"]),
            "cpu_ns": on_cpu,
        }
    return found


def memory_kib(pid: int) -> dict[str, int]:
    rollup = dict(line.split(":", 1) for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:])
    kib = {name: int(value.split()[0]) for name, value in rollup.items()}
    return {"pss": kib["Pss"], "rss": kib["Rss"], "uss": kib["Private_Clean"] + kib["Private_Dirty"]}


class Window:
    """Counts what a process does between `start` and `stop`.

    Processor time comes from the process's clock, so it is complete. Context switches exist per live thread only:
    a sampler looks 10 times a second, so a thread that ends counts up to its last sample. `cpu_unseen_ns` is the
    processor time no sampled thread accounts for, which bounds what was missed."""

    def __init__(self, pid: int, compositor: int) -> None:
        self.pid, self.compositor = pid, compositor
        self.before = threads(pid)
        self.latest = dict(self.before)
        self.done = threading.Event()
        self.sampler = threading.Thread(target=self._sample, daemon=True)
        self.children = children_cpu_ms(pid)
        self.compositor_cpu = cpu_ns(compositor)
        self.cpu = cpu_ns(pid)
        self.began = time.monotonic_ns()
        self.sampler.start()

    def _sample(self) -> None:
        while not self.done.wait(0.1):
            try:
                self.latest |= threads(self.pid)
            except OSError:
                return

    def stop(self) -> dict[str, Any]:
        cpu, ended = cpu_ns(self.pid), time.monotonic_ns()
        compositor_cpu = cpu_ns(self.compositor)
        self.done.set()
        self.sampler.join()
        alive = threads(self.pid)
        self.latest |= alive
        rows = []
        for tid, now in self.latest.items():
            old = self.before.get(tid, {"voluntary": 0, "involuntary": 0, "cpu_ns": 0})
            row = {key: now[key] - old[key] for key in ("voluntary", "involuntary", "cpu_ns")}
            rows.append({"tid": int(tid), "name": now["name"], "ended": tid not in alive, **row})
        spent = cpu - self.cpu
        return {
            "wall_ns": ended - self.began,
            "cpu_ns": spent,
            "cpu_unseen_ns": max(0, spent - sum(r["cpu_ns"] for r in rows)),
            "children_cpu_ms": children_cpu_ms(self.pid) - self.children,
            "compositor_cpu_ns": compositor_cpu - self.compositor_cpu,
            "voluntary": sum(r["voluntary"] for r in rows),
            "involuntary": sum(r["involuntary"] for r in rows),
            "threads": rows,
        }


def drain(pid: int, limit: float = 5) -> bool:
    """Waits until a process has used under 1 ms of processor time in 200 ms. False if it never does."""
    until, last = time.monotonic() + limit, cpu_ns(pid)
    while time.monotonic() < until:
        time.sleep(0.2)
        now = cpu_ns(pid)
        if now - last < 1_000_000:
            return True
        last = now
    return False


def _policies(name: str) -> list[str]:
    files = Path("/sys/devices/system/cpu/cpufreq").glob(f"policy*/{name}")
    return sorted({f.read_text().strip() for f in files})


def machine() -> dict[str, Any]:
    cpuinfo = Path("/proc/cpuinfo").read_text()
    return {
        "kernel": platform.release(),
        "cpu": next(line.split(":", 1)[1].strip() for line in cpuinfo.splitlines() if line.startswith("model name")),
        "cpus": os.cpu_count(),
        "governor": _policies("scaling_governor"),
        "energy_preference": _policies("energy_performance_preference"),
    }


def backend(pid: int, log: str) -> dict[str, Any]:
    """What draws the window, from open devices, loaded libraries and what Rune logs (RUNE_GPU_LOG)."""
    devices = []
    for fd in Path(f"/proc/{pid}/fd").iterdir():
        try:
            target = os.readlink(fd)
        except FileNotFoundError:
            continue
        if target.startswith(("/dev/dri/", "/dev/nvidia")):
            devices.append(target)
    maps = Path(f"/proc/{pid}/maps").read_text().splitlines()
    names = ("vulkan", "libEGL", "libGLX", "nvidia", "gallium", "radeon", "lvp")
    libraries = sorted({line.split()[-1].rsplit("/", 1)[-1] for line in maps if ".so" in line and any(n in line for n in names)})
    lines = [line for line in log.splitlines() if line.startswith("rune: ")]
    surface = next((line for line in reversed(lines) if "a surface draws with" in line), None)
    if surface:
        used = "cpu" if any(n in surface for n in ("llvmpipe", "lavapipe", "SwiftShader")) else "gpu"
    else:
        used = "unknown" if devices else "cpu"
    return {"used": used, "devices": sorted(set(devices)), "libraries": libraries, "log": lines[-4:]}
