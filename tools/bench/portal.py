"""A private session bus with xdg-desktop-portal and scout behind it, and just enough D-Bus to ask for a dialog.

The caller stays connected, as an app does: the portal withdraws the dialogs of a program that has gone."""

import os
import shutil
import signal
import socket
import struct
import subprocess
import time
from pathlib import Path
from types import TracebackType

NAME = "org.freedesktop.impl.portal.desktop.scout"
PORTAL = ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.FileChooser")
BUS = ("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus")


def pad(data: bytes, to: int) -> bytes:
    return data + bytes(-len(data) % to)


def text(value: str) -> bytes:
    raw = value.encode()
    return struct.pack("<I", len(raw)) + raw + b"\0"


def signature(value: str) -> bytes:
    return bytes([len(value)]) + value.encode() + b"\0"


def message(serial: int, target: tuple[str, str, str], member: str, types: str, body: bytes) -> bytes:
    name, path, interface = target
    fields = b""
    for code, kind, value in ((1, "o", path), (2, "s", interface), (3, "s", member), (6, "s", name), (8, "g", types)):
        if value:
            fields = pad(fields, 8) + bytes([code]) + signature(kind)
            fields = fields + signature(value) if kind == "g" else pad(fields, 4) + text(value)
    header = struct.pack("<cBBBII", b"l", 1, 0, 1, len(body), serial) + struct.pack("<I", len(fields)) + fields
    return pad(header, 8) + body


def open_file(title: str, token: str, folder: Path) -> bytes:
    """The arguments of OpenFile: no parent window, a title, and options."""
    options = pad(b"", 8) + text("handle_token") + signature("s")
    options = pad(options, 4) + text(token)
    options = pad(options, 8) + text("current_folder") + signature("ay")
    raw = os.fsencode(folder) + b"\0"
    options = pad(options, 4) + struct.pack("<I", len(raw)) + raw
    start = pad(text(""), 4) + text(title)
    start = pad(start, 4) + struct.pack("<I", len(options))
    return pad(start, 8) + options


class Client:
    def __init__(self, address: str) -> None:
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(address.removeprefix("unix:path=").split(",")[0])
        self.socket.settimeout(20)
        self.socket.sendall(b"\0AUTH EXTERNAL " + str(os.getuid()).encode().hex().encode() + b"\r\n")
        if not self.socket.recv(200).startswith(b"OK"):
            raise RuntimeError("the private bus refused the connection")
        self.socket.sendall(b"BEGIN\r\n")
        self.serial = 0
        self.call(BUS, "Hello")
        self.call(BUS, "AddMatch", "s", text("type='signal',interface='org.freedesktop.portal.Request'"))

    def send(self, target: tuple[str, str, str], member: str, types: str = "", body: bytes = b"") -> int:
        self.serial += 1
        self.socket.sendall(message(self.serial, target, member, types, body))
        return self.serial

    def call(self, target: tuple[str, str, str], member: str, types: str = "", body: bytes = b"") -> bytes:
        serial = self.send(target, member, types, body)
        while True:
            kind, header, answer = self.receive()
            # Header field 5, a uint32, names the call that this answers.
            if kind in (2, 3) and b"\x05\x01u\0" + struct.pack("<I", serial) in header:
                if kind == 3:
                    raise RuntimeError(f"{member} failed: {answer!r}")
                return answer

    def response(self) -> tuple[int, bytes]:
        """How the next dialog ended: 0 for a choice, and what it answered."""
        while True:
            kind, header, body = self.receive()
            if kind == 4 and b"org.freedesktop.portal.Request\0" in header and b"Response\0" in header:
                return struct.unpack_from("<I", body)[0], body

    def receive(self) -> tuple[int, bytes, bytes]:
        start = self._exactly(16)
        body, _, fields = struct.unpack_from("<III", start, 4)
        header = self._exactly(fields + -fields % 8)
        return start[1], header, self._exactly(body)

    def _exactly(self, count: int) -> bytes:
        data = b""
        while len(data) < count:
            chunk = self.socket.recv(count - len(data))
            if not chunk:
                raise RuntimeError("the private bus hung up")
            data += chunk
        return data


class Portal:
    """The bus starts scout and the portal on demand. Only scout.portal is known to it, so no other backend answers."""

    def __init__(self, folder: Path, binary: Path, variables: dict[str, str]) -> None:
        shutil.rmtree(folder, ignore_errors=True)
        services, portals = folder / "share/dbus-1/services", folder / "portals"
        services.mkdir(parents=True)
        portals.mkdir()
        shutil.copy(binary.parent.parent / "share/xdg-desktop-portal/portals/scout.portal", portals)
        (portals / "scouttest-portals.conf").write_text("[preferred]\ndefault=scout\n")
        start = folder / "portal.sh"
        start.write_text(
            f"#!/usr/bin/env bash\nexport XDG_DESKTOP_PORTAL_DIR='{portals}' XDG_CURRENT_DESKTOP=scouttest\n"
            f"unset NIX_XDG_DESKTOP_PORTAL_DIR\nexec {os.environ['SCOUT_XDP']} > '{folder}/portal.log' 2>&1\n"
        )
        start.chmod(0o755)
        for name, command in ((NAME, f"{binary} --service"), (PORTAL[0], str(start))):
            (services / f"{name}.service").write_text(f"[D-BUS Service]\nName={name}\nExec={command}\n")
        environment = variables | {"XDG_DATA_DIRS": f"{folder}/share:{os.environ.get('XDG_DATA_DIRS', '')}"}
        del environment["DBUS_SESSION_BUS_ADDRESS"]
        self.log = (folder / "bus.log").open("w")
        self.daemon = subprocess.Popen(
            ["dbus-daemon", "--session", "--nofork", "--print-address"],
            stdout=subprocess.PIPE, stderr=self.log, text=True, env=environment, start_new_session=True,
        )  # fmt: skip
        assert self.daemon.stdout
        self.client = Client(self.daemon.stdout.readline().strip())

    def __enter__(self) -> "Portal":
        return self

    def __exit__(self, kind: type[BaseException] | None, error: BaseException | None, trace: TracebackType | None) -> None:
        self.client.socket.close()
        for pid in [*self._children(), self.daemon.pid]:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        self.daemon.wait()
        self.log.close()

    def _children(self) -> list[int]:
        """What the bus started. Everything in its session, which starts with the bus itself."""
        found = []
        for stat in Path("/proc").glob("[0-9]*/stat"):
            try:
                fields = stat.read_text().rpartition(")")[2].split()
            except (FileNotFoundError, ProcessLookupError):
                continue
            if int(fields[3]) == self.daemon.pid or int(fields[1]) == self.daemon.pid:
                found.append(int(stat.parent.name))
        return [pid for pid in found if pid != self.daemon.pid]

    def owner(self) -> int | None:
        """The process of scout's service, if it runs."""
        try:
            return struct.unpack("<I", self.client.call(BUS, "GetConnectionUnixProcessID", "s", text(NAME)))[0]
        except RuntimeError:
            return None

    def end_service(self) -> None:
        pid = self.owner()
        if pid is None:
            raise RuntimeError("the service does not run")
        os.kill(pid, signal.SIGTERM)
        until = time.monotonic() + 5
        while self.owner() is not None:
            if time.monotonic() > until:
                raise RuntimeError("the service did not end")
            time.sleep(0.02)

    def ask(self, token: str, folder: Path) -> int:
        """Requests a dialog. Returns when, on the monotonic clock."""
        at = time.monotonic_ns()
        self.client.send(PORTAL, "OpenFile", "ssa{sv}", open_file("Bench dialog", token, folder))
        return at
