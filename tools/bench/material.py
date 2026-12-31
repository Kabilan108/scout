"""Folders and files to browse. All of it is made here; none of it is the user's."""

import io
import os
import subprocess
import tarfile
from pathlib import Path

FOLDERS = {"small": 200, "medium": 5_000, "large": 100_000}
EXTENSIONS = ("txt", "py", "md", "cpp")
SUFFIXES = {"png": "png", "jpeg": "jpg", "webp": "webp", "pdf": "pdf", "source": "cpp", "archive": "tar.gz"}
# Pictures and the PDF have a bar in this color, which proves that they are the ones on screen.
MARK = "ff00ff"
MARKED = ("png", "jpeg", "webp", "pdf")
VARIANTS = 400
IMAGES = 24
GIF = "11-moving.gif"
# Raised whenever what `build` makes changes, so that old files are not taken for new ones.
VERSION = 2


def item(row: int) -> str:
    """The name on a row of a list folder. Names sort in the order of rows."""
    return f"item-{row:06}.{EXTENSIONS[row % len(EXTENSIONS)]}"


def _text(variant: int, extension: str) -> str:
    def line(i: int) -> str:
        return {
            "txt": f"Line {i} of note {variant}: some plain words to fill the pane.",
            "py": f"def step_{variant}_{i}(value: int) -> int:  # note {i}\n    return value * {i} + {variant}",
            "md": f"## Part {i} of {variant}\n\nSome *words* with `code` and a [link](https://example.com/{i}).",
            "cpp": f'static int step{i}(int v) {{ return v * {i} + {variant}; }} // "{variant}"',
        }[extension]

    return "\n".join(map(line, range(40))) + "\n"


def _list_folder(folder: Path, count: int, originals: Path) -> None:
    """`count` names, hard links to 400 files: real ones would take 400 MB in the large folder."""
    folder.mkdir(parents=True)
    for row in range(count):
        os.link(originals / item(row % VARIANTS), folder / item(row))


def _pdf() -> bytes:
    lines = "".join(f"1 0 0 1 60 {740 - 14 * i} Tm (Line {i} of a page with some words on it) Tj " for i in range(45))
    content = f"1 0 1 rg 0 0 60 792 re f 0 0 0 rg BT /F1 10 Tf {lines} ET".encode()
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length %d >> stream\n%s\nendstream" % (len(content), content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    out, offsets = b"%PDF-1.4\n", []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += b"%d 0 obj %s endobj\n" % (number, body)
    table = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % offset for offset in offsets)
    return out + b"trailer << /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, table)


def _picture(path: Path, size: tuple[int, int], *options: str, seed: int = 7) -> None:
    """With the grain of a photo, so that decoding it is real work."""
    width, height = size
    subprocess.run(
        ["magick", "-seed", str(seed), "-size", f"{width}x{height}", "plasma:fractal", "-attenuate", "0.3", "+noise", "gaussian"]
        + ["-fill", f"#{MARK}", "-draw", f"rectangle 0,0 {width // 8},{height}", "-depth", "8", "-strip", *options, str(path)],
        check=True,
    )


def image(row: int) -> str:
    return f"image-{row:02}.{('jpg', 'png', 'webp')[row % 3]}"


def _image_folder(folder: Path) -> None:
    folder.mkdir(parents=True)
    for row in range(IMAGES):
        _picture(folder / image(row), (1920, 1200), seed=row)


def _gif_folder(folder: Path) -> None:
    """One GIF of 24 pictures at 20 a second, for ever. Every pixel changes with each."""
    folder.mkdir(parents=True)
    (folder / "10-rest.txt").touch()
    frames = [part for i in range(24) for part in ("(", "-seed", str(i), "-size", "480x360", "plasma:fractal", ")")]
    subprocess.run(["magick", "-delay", "5", "-loop", "0", *frames, str(folder / GIF)], check=True)


def _archive(path: Path) -> None:
    with tarfile.open(path, "w:gz") as archive:
        for i in range(2_000):
            info = tarfile.TarInfo(f"project/part-{i // 50:02}/file-{i:04}.txt")
            info.size = 200
            archive.addfile(info, io.BytesIO(bytes(200)))


def preview_names() -> list[str]:
    """An empty file, then one to preview, for each kind, in the order of rows."""
    return [name for i, (kind, suffix) in enumerate(SUFFIXES.items()) for name in (f"{i}0-rest.txt", f"{i}1-{kind}.{suffix}")]


def _preview_folder(folder: Path) -> None:
    folder.mkdir(parents=True)
    for name in preview_names():
        path = folder / name
        kind = path.name.split("-")[1].split(".")[0]
        match kind:
            case "rest":
                path.touch()
            case "png" | "webp":
                _picture(path, (2560, 1600))
            case "jpeg":
                _picture(path, (6000, 4000), "-quality", "90")
            case "pdf":
                path.write_bytes(_pdf())
            case "source":
                path.write_text("".join(_text(v, "cpp") for v in range(50)))
            case "archive":
                _archive(path)


def build(root: Path) -> None:
    """Everything, once: `root` is complete when it exists."""
    if root.exists():
        return
    unfinished = root.with_name(root.name + f".{os.getpid()}")
    originals = unfinished / "originals"
    originals.mkdir(parents=True)
    for v in range(VARIANTS):
        (originals / item(v)).write_text(_text(v, EXTENSIONS[v % len(EXTENSIONS)]))
    for name, count in FOLDERS.items():
        _list_folder(unfinished / name, count, originals)
    for name in ("alpha", "beta"):
        _list_folder(unfinished / "tree" / name, FOLDERS["small"], originals)
    _preview_folder(unfinished / "tree" / "shown")
    _image_folder(unfinished / "images")
    _gif_folder(unfinished / "moving")
    unfinished.rename(root)
    # So many new files keep the disk busy for a while, and a program that starts then waits for it.
    os.sync()
