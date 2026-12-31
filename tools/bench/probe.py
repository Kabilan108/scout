"""What the kernel says about a process and the machine."""

import os
import platform
import select
import signal
import subprocess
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
            on_cpu, waiting = map(int, (task / "schedstat").read_text().split()[:2])
        except (FileNotFoundError, ProcessLookupError):
            continue
        found[task.name] = {
            "name": status["Name"].strip(),
            "voluntary": int(status["voluntary_ctxt_switches"]),
            "involuntary": int(status["nonvoluntary_ctxt_switches"]),
            "cpu_ns": on_cpu,
            "waiting_ns": waiting,
        }
    return found


def memory_kib(pid: int) -> dict[str, int]:
    rollup = dict(line.split(":", 1) for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:])
    kib = {name: int(value.split()[0]) for name, value in rollup.items()}
    return {"pss": kib["Pss"], "rss": kib["Rss"], "uss": kib["Private_Clean"] + kib["Private_Dirty"]}


class Instructions:
    """Instructions in user mode of a process and what it starts, from `perf stat`. The count hardly depends on load."""

    def __init__(self, pid: int) -> None:
        orders, self.orders = os.pipe()
        self.answers, answers = os.pipe()
        command = [
            "perf",
            "stat",
            "-x",
            ";",
            "-e",
            "instructions:u",
            "-p",
            str(pid),
            "-D",
            "-1",
            "--control",
            f"fd:{orders},{answers}",
        ]
        self.perf = subprocess.Popen(
            command, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, pass_fds=(orders, answers)
        )
        os.close(orders)
        os.close(answers)
        # It answers once it is attached.
        self._order("disable")

    def start(self) -> None:
        self._order("enable")

    def _order(self, order: str) -> None:
        try:
            os.write(self.orders, f"{order}\n".encode())
            ready = select.select([self.answers], [], [], 10)[0]
        except BrokenPipeError:
            ready = []
        if not ready or not os.read(self.answers, 16).startswith(b"ack"):
            self.perf.kill()
            raise RuntimeError(f"perf does not count: {self.perf.communicate()[1].strip()}")

    def stop(self) -> dict[str, float]:
        self._order("disable")
        self.perf.send_signal(signal.SIGINT)
        fields = next(line for line in self.perf.communicate()[1].splitlines() if "instructions" in line).split(";")
        os.close(self.orders)
        os.close(self.answers)
        # What perf says of a process that never ran.
        if fields[0] == "<not counted>":
            return {"instructions": 0, "instructions_counted_percent": 0}
        # Below 100% another program shared the counter, and perf scaled its count up.
        return {"instructions": int(fields[0]), "instructions_counted_percent": float(fields[4])}


def machine_counters() -> dict[str, int]:
    """Since boot: pages that programs had to free themselves to get memory, and microseconds in which some program waited
    for memory, for a disk or for a processor. `io_full_us` is when nothing could go on because of the disk."""
    vmstat = dict(line.split() for line in Path("/proc/vmstat").read_text().splitlines())
    counters = {"direct_reclaim_pages": int(vmstat["pgscan_direct"])}
    for name in ("memory", "io", "cpu"):
        pressure = Path(f"/proc/pressure/{name}")
        if pressure.exists():
            some, *full = (int(line.rpartition("=")[2]) for line in pressure.read_text().splitlines())
            counters[f"{name}_pressure_us"] = some
            if name == "io" and full:
                counters["io_full_us"] = full[0]
    return counters


def wait_for_disk(limit: float = 180) -> float:
    """Until the disk held everything up for less than 2% of the last 10 seconds. Returns how long that took. One that is
    still writing what a build left behind stops any program for seconds, and what measures it too."""
    began = time.monotonic()
    pressure = Path("/proc/pressure/io")
    while pressure.exists() and time.monotonic() - began < limit:
        full = pressure.read_text().splitlines()[-1]
        if float(full.split("avg10=")[1].split()[0]) < 2:
            break
        time.sleep(1)
    return time.monotonic() - began


def stood_still(during: dict[str, int], elapsed: float) -> str:
    """Why nothing measured in `elapsed` seconds says anything about a program, or nothing: the disk held up everything."""
    seconds = during.get("io_full_us", 0) / 1e6
    return f"the disk held up the whole machine for {seconds:.1f} s of {elapsed:.0f}" if seconds > max(0.5, elapsed / 20) else ""


def can_count() -> bool:
    try:
        count = Instructions(os.getpid())
        count.start()
        count.stop()
    except (OSError, RuntimeError, StopIteration, ValueError):
        return False
    return True


class Window:
    """Counts what a process does between its start and `stop`, in as many `segments` as were asked for.

    Processor time comes from the process's clock, so it is complete. Context switches exist per live thread only:
    a sampler looks 10 times a second, so a thread that ends counts up to its last sample. `cpu_unseen_ns` is the
    processor time no sampled thread accounts for, which bounds what was missed."""

    def __init__(self, pid: int, compositor: int, instructions: bool = False, segments: int = 1) -> None:
        self.pid, self.compositor = pid, compositor
        # Attached before anything is counted, since that takes a while.
        self.counters = [Instructions(pid) for _ in range(segments)] if instructions else []
        self.latest: dict[str, dict[str, Any]] = {}
        self.main_states: dict[str, int] = {}
        self.done = threading.Event()
        self.sampler = threading.Thread(target=self._sample, daemon=True)
        self._begin()
        self.sampler.start()

    def _begin(self) -> None:
        self.main_states = {}
        self.machine = machine_counters()
        self.compositor_before = threads(self.compositor)
        self.before = threads(self.pid)
        self.latest = dict(self.before)
        self.children = children_cpu_ms(self.pid)
        self.compositor_cpu = cpu_ns(self.compositor)
        self.cpu = cpu_ns(self.pid)
        self.began = time.monotonic_ns()
        if self.counters:
            self.counters[0].start()

    def _sample(self) -> None:
        while not self.done.wait(0.1):
            try:
                self.latest |= threads(self.pid)
                main = Path(f"/proc/{self.pid}")
                state = main.joinpath("stat").read_text().rpartition(")")[2].split()[0]
                doing = f"{state} {main.joinpath('wchan').read_text()}"
                self.main_states[doing] = self.main_states.get(doing, 0) + 1
            except OSError:
                return

    def split(self) -> dict[str, Any]:
        """What happened in this segment. The next one begins where it ends."""
        counted = self._end()
        self._begin()
        return counted

    def stop(self) -> dict[str, Any]:
        counted = self._end()
        self.done.set()
        self.sampler.join()
        return counted

    def _end(self) -> dict[str, Any]:
        cpu, ended = cpu_ns(self.pid), time.monotonic_ns()
        compositor_cpu = cpu_ns(self.compositor)
        instructions = self.counters.pop(0).stop() if self.counters else {}
        alive = threads(self.pid)
        latest = self.latest | alive
        compositor_waiting = sum(
            now["waiting_ns"] - self.compositor_before.get(tid, now)["waiting_ns"]
            for tid, now in threads(self.compositor).items()
        )
        rows = []
        for tid, now in latest.items():
            old = self.before.get(tid, {"voluntary": 0, "involuntary": 0, "cpu_ns": 0, "waiting_ns": 0})
            row = {key: now[key] - old[key] for key in ("voluntary", "involuntary", "cpu_ns", "waiting_ns")}
            rows.append({"tid": int(tid), "name": now["name"], "ended": tid not in alive, **row})
        spent = cpu - self.cpu
        if spent and not instructions.get("instructions"):
            # It ran, so none counted means that the count failed.
            instructions = {}
        return instructions | {
            "wall_ns": ended - self.began,
            "cpu_ns": spent,
            "cpu_unseen_ns": max(0, spent - sum(r["cpu_ns"] for r in rows)),
            "children_cpu_ms": children_cpu_ms(self.pid) - self.children,
            "compositor_cpu_ns": compositor_cpu - self.compositor_cpu,
            "compositor_waiting_ns": compositor_waiting,
            # What the main thread was seen at, 10 times a second: running, waiting for input, stuck on a disk.
            "main_thread": self.main_states,
            "machine": {name: count - self.machine[name] for name, count in machine_counters().items()},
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


def gpu_busy_percent() -> int | None:
    """How busy the graphics card is, on an NVIDIA one. A lock on this machine doesn't hold off every job on the card."""
    try:
        command = ["nvidia-smi", "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"]
        return int(subprocess.run(command, check=True, capture_output=True, text=True, timeout=10).stdout.splitlines()[0])
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        return None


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
