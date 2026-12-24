#!/usr/bin/env python3
"""Builds what people download: a .deb, and a .tar.gz for other distributions.

    python3 scripts/package.py brain DIR             the brain: its own Python with exact packages, in DIR/brain
    python3 scripts/package.py all BINARY OUT        both files and SHA256SUMS, from a built `drivon`, in OUT
    python3 scripts/package.py lock                  write scripts/brain-lock.txt again (needs uv)

The Python is a relocatable build from python-build-standalone, pinned by
SHA-256. The packages are the exact pins in pyproject.toml, installed from the
hash lock. Nothing on the user's computer is changed or downloaded later.
"""

from __future__ import annotations

import gzip
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LOCK = ROOT / "scripts" / "brain-lock.txt"
CACHE = ROOT / "build" / "cache"

PYTHON, RELEASE = "3.13.18", "20261124"
ASSET = f"cpython-{PYTHON}+{RELEASE}-x86_64-unknown-linux-gnu-install_only_stripped.tar.gz"
SHA256 = "b56ceb4fc1d8f0c49b7bd4dc91cd176bad7b86a88b9fc509bae6b10b3ee36692"
MINOR = PYTHON.rsplit(".", 1)[0]

# Parts of Python that the brain never uses.
UNUSED = ["test", "idlelib", "tkinter", "turtledemo", "ensurepip", "lib2to3", "pydoc_data"]

# What the program is linked with or starts. Debian 13 and Ubuntu 24.04 renamed
# some libraries (t64).
DEPENDS = [
    "libc6 (>= 2.35)",
    "libwebkit2gtk-4.1-0",
    "libgtk-3-0t64 | libgtk-3-0",
    "libasound2t64 | libasound2",
    "libpipewire-0.3-0t64 | libpipewire-0.3-0",
    "at-spi2-core",
    "espeak-ng",
    "dbus-user-session | dbus-x11",
]
RECOMMENDS = ["xdg-desktop-portal", "xwayland", "gnome-keyring | kwalletmanager", "fonts-dejavu-core"]


def version() -> str:
    text = (ROOT / "clients" / "Cargo.toml").read_text(encoding="utf-8")
    return tomllib.loads(text)["workspace"]["package"]["version"]


def digest(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def pins() -> dict[str, str]:
    """The brain's packages on Linux, and the one that builds it."""
    data = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    out = {}
    for dep in data["project"]["dependencies"] + data["build-system"]["requires"]:
        spec, _, marker = dep.partition(";")
        if "darwin" in marker or "win32" in marker:
            continue
        if marker.strip():
            raise SystemExit(f"error: a marker this script does not know: {dep}")
        m = re.fullmatch(r"([A-Za-z0-9_.-]+)==([\w.+-]+)", spec.strip())
        if not m:
            raise SystemExit(f"error: not pinned to an exact version: {dep}")
        out[re.sub(r"[-_.]+", "-", m[1]).lower()] = m[2]
    return out


def check_lock() -> None:
    locked = dict(re.findall(r"^([\w.-]+)==([\w.+-]+)", LOCK.read_text(encoding="utf-8"), re.M))
    if locked != pins():
        differ = sorted(set(locked.items()) ^ set(pins().items()))
        raise SystemExit(f"error: {LOCK.name} is not what pyproject.toml pins (run: package.py lock): {differ}")


def write_lock() -> None:
    with tempfile.NamedTemporaryFile("w", suffix=".txt") as f:
        f.writelines(f"{n}=={v}\n" for n, v in sorted(pins().items()))
        f.flush()
        cmd = ["uv", "pip", "compile", f.name, "--generate-hashes", "--no-deps", "--no-header", "--no-annotate"]
        cmd += ["--python-version", MINOR, "--python-platform", "x86_64-manylinux_2_34", "--quiet"]
        subprocess.run([*cmd, "--index-url", "https://pypi.org/simple", "-o", str(LOCK)], check=True)
    check_lock()


def runtime() -> Path:
    CACHE.mkdir(parents=True, exist_ok=True)
    file = CACHE / ASSET
    if not file.exists():
        base = "https://github.com/astral-sh/python-build-standalone/releases/download"
        part = file.with_suffix(".part")
        url = f"{base}/{RELEASE}/{ASSET.replace('+', '%2B')}"
        subprocess.run(["curl", "-fsSL", "--retry", "3", "-o", str(part), url], check=True)
        part.rename(file)
    if digest(file) != SHA256:
        file.unlink()
        raise SystemExit(f"error: {ASSET} is not the file that is expected; deleted it")
    return file


def brain(into: Path) -> Path:
    check_lock()
    out = into / "brain"
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    with tarfile.open(runtime()) as tar:
        tar.extractall(out, filter="data")
    top = out / "python"
    py = top / "bin" / "python3"
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PIP_", "PYTHON"))}
    env |= {"PIP_CONFIG_FILE": os.devnull, "PIP_NO_INPUT": "1"}
    pip = [py, "-I", "-m", "pip", "install", "--quiet", "--disable-pip-version-check", "--no-deps", "--no-compile"]
    pip += ["--no-warn-script-location"]
    locked = ["--require-hashes", "--only-binary", ":all:", "--index-url", "https://pypi.org/simple", "-r", LOCK]
    with tempfile.TemporaryDirectory() as tmp:
        project = Path(tmp) / "project"  # a clean copy: setuptools writes next to it
        shutil.copytree(ROOT / "src", project / "src", ignore=shutil.ignore_patterns("__pycache__", "*.egg-info"))
        for name in ("pyproject.toml", "README.md", "LICENSE"):
            shutil.copy2(ROOT / name, project / name)
        subprocess.run([*pip, *locked], check=True, env=env, cwd=tmp)
        subprocess.run([*pip, "--no-build-isolation", "--no-index", project], check=True, env=env, cwd=tmp)
        subprocess.run([py, "-I", "-m", "pip", "check"], check=True, env=env, cwd=tmp, stdout=subprocess.DEVNULL)
    lib = top / "lib" / f"python{MINOR}"
    site = lib / "site-packages"
    for name in UNUSED:
        shutil.rmtree(lib / name, ignore_errors=True)
    gone = [*lib.glob("config-*"), *(lib / "lib-dynload").glob("_tkinter*"), top / "include", top / "share"]
    gone += [p for p in (top / "lib").iterdir() if re.match(r"(lib)?(tcl|tk|itcl|thread)\d|pkgconfig$", p.name)]
    gone += [p for n in ("pip", "setuptools", "_distutils_hack", "distutils-prec") for p in site.glob(n + "*")]
    # Scripts hold this machine's paths; the app starts Python itself.
    gone += [p for p in (top / "bin").iterdir() if p.name not in ("python3", f"python{MINOR}")]
    gone += [*site.glob("*.dist-info/direct_url.json"), *top.rglob("__pycache__")]
    for p in gone:
        if p.is_dir() and not p.is_symlink():
            shutil.rmtree(p)
        else:
            p.unlink(missing_ok=True)
    # Compiled once, valid wherever it is installed: the app never writes here.
    compile_all = ["-I", "-B", "-m", "compileall", "-f", "-q", "-j", "0", "--invalidation-mode", "unchecked-hash"]
    subprocess.run([py, *compile_all, "-s", top, "-p", "/", lib], check=True, env=env, stdout=subprocess.DEVNULL)
    names = "freefall.cli, freefall.server, websockets, PIL, mss, mcp, cryptography, pydantic_core"
    subprocess.run([py, "-I", "-B", "-c", f"import {names}"], check=True, cwd="/", env={"PATH": "/usr/bin:/bin"})
    return out


def write(path: Path, text: str, mode: int = 0o644) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    path.chmod(mode)


def share(into: Path) -> None:
    """The menu entry and the icons, as they lie under /usr/share."""
    apps = into / "applications"
    apps.mkdir(parents=True)
    shutil.copy(ROOT / "packaging" / "drivon.desktop", apps)
    icons = into / "icons" / "hicolor"
    for size in (48, 128, 256):
        (icons / f"{size}x{size}" / "apps").mkdir(parents=True)
        shutil.copy(ROOT / "packaging" / "icons" / f"{size}.png", icons / f"{size}x{size}" / "apps" / "drivon.png")
    (icons / "scalable" / "apps").mkdir(parents=True)
    shutil.copy(ROOT / "clients" / "app" / "icon.svg", icons / "scalable" / "apps" / "drivon.svg")


INSTALL = """#!/bin/sh
# Installs DriVon for you alone, in ~/.local. No root needed.
set -e
here=$(cd "$(dirname "$0")" && pwd)
share=${XDG_DATA_HOME:-$HOME/.local/share}
app=$HOME/.local/lib/drivon
if ldd "$here/drivon/drivon" | grep "not found"; then
    echo "These libraries are missing. Install WebKitGTK 4.1, GTK 3, PipeWire and ALSA with your package manager:"
    echo "  Fedora:   sudo dnf install webkit2gtk4.1 gtk3 pipewire-libs alsa-lib espeak-ng"
    echo "  Arch:     sudo pacman -S webkit2gtk-4.1 gtk3 pipewire alsa-lib espeak-ng"
    echo "  openSUSE: sudo zypper install libwebkit2gtk-4_1-0 libgtk-3-0 libpipewire-0_3-0 libasound2 espeak-ng"
    exit 1
fi
command -v espeak-ng >/dev/null || echo "Note: install espeak-ng too, if DriVon should read replies aloud."
rm -rf "$app"
mkdir -p "$HOME/.local/lib" "$HOME/.local/bin" "$share"
cp -r "$here/drivon" "$app"
ln -sf "$app/drivon" "$HOME/.local/bin/drivon"
cp -r "$here/share/." "$share/"
sed -i "s|^Exec=drivon|Exec=\\"$app/drivon\\"|" "$share/applications/drivon.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$share/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$share/icons/hicolor" || true
echo "DriVon is installed. Start it from your app menu, or run: $app/drivon"
"""

UNINSTALL = """#!/bin/sh
# Removes what install.sh installed. Your settings in ~/.local/share/drivon stay.
share=${XDG_DATA_HOME:-$HOME/.local/share}
"$HOME/.local/lib/drivon/drivon" --quit 2>/dev/null
rm -rf "$HOME/.local/lib/drivon"
rm -f "$HOME/.local/bin/drivon" "$share/applications/drivon.desktop" "$share"/icons/hicolor/*/apps/drivon.*
rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/drivon.desktop"
echo "DriVon is removed."
"""

ABOUT = """Talk, and your computer does it
 DriVon sees the screen, listens while you talk, and acts: it opens apps,
 clicks and types for you. It works with the model of your choice.
 .
 It is built on Freefall (MIT licence)."""


def app(binary: Path, into: Path) -> None:
    into.mkdir(parents=True)
    shutil.copy(binary, into / "drivon")
    (into / "drivon").chmod(0o755)
    brain(into)
    shutil.copy(ROOT / "LICENSE", into)


def everything(binary: Path, out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    number = version()
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        portable = work / f"DriVon-{number}-linux-x86_64"
        app(binary, portable / "drivon")
        share(portable / "share")
        write(portable / "install.sh", INSTALL, 0o755)
        write(portable / "uninstall.sh", UNINSTALL, 0o755)

        deb = work / "deb"
        shutil.copytree(portable / "drivon", deb / "usr/lib/drivon", symlinks=True)
        shutil.copytree(portable / "share", deb / "usr/share")
        (deb / "usr/bin").mkdir()
        (deb / "usr/bin/drivon").symlink_to("../lib/drivon/drivon")
        docs = deb / "usr/share/doc/drivon"
        docs.mkdir(parents=True)
        (deb / "usr/lib/drivon/LICENSE").rename(docs / "copyright")
        size = sum(p.stat().st_size for p in deb.rglob("*") if p.is_file() and not p.is_symlink()) // 1024
        write(
            deb / "DEBIAN/control",
            f"Package: drivon\nVersion: {number}\nArchitecture: amd64\nSection: utils\nPriority: optional\n"
            f"Maintainer: tawfiqueabrar <209384681+tawfiqueabrar@users.noreply.github.com>\n"
            f"Homepage: https://github.com/tawfiqueabrar/DriVon_Linux\nInstalled-Size: {size}\n"
            f"Depends: {', '.join(DEPENDS)}\nRecommends: {', '.join(RECOMMENDS)}\nDescription: {ABOUT}\n",
        )
        for p in work.rglob("*"):
            if p.is_dir():
                p.chmod(0o755)
        names = [f"DriVon-Linux-x64.{end}" for end in ("deb", "tar.gz")]
        cmd = ["dpkg-deb", "--root-owner-group", "-Zxz", "--build", deb, out / names[0]]
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)

        def plain(t: tarfile.TarInfo) -> tarfile.TarInfo:
            t.uid = t.gid = t.mtime = 0
            t.uname = t.gname = ""
            return t

        with gzip.GzipFile(out / names[1], "wb", mtime=0) as z, tarfile.open(fileobj=z, mode="w") as tar:
            tar.add(portable, portable.name, filter=plain)
    write(out / "SHA256SUMS.txt", "".join(f"{digest(out / n)}  {n}\n" for n in names))
    for n in names:
        print(f"{n}: {(out / n).stat().st_size / 1e6:.1f} MB")


def main() -> None:
    match sys.argv[1:]:
        case ["brain", into]:
            print(brain(Path(into).resolve()))
        case ["all", binary, out]:
            everything(Path(binary).resolve(), Path(out).resolve())
        case ["lock"]:
            write_lock()
        case _:
            raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
