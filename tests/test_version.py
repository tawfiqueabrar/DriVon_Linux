"""One version for each part: every copy of it matches."""

from __future__ import annotations

import re
import tomllib
from pathlib import Path

import freefall

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]["version"]


def test_the_version_is_a_release_version():
    assert re.fullmatch(r"\d+\.\d+\.\d+", VERSION), VERSION


def test_the_package_reports_it():
    assert freefall.__version__ == VERSION


def test_the_app_and_its_lock_entries_have_one_version():
    cargo = tomllib.loads((ROOT / "clients" / "Cargo.toml").read_text(encoding="utf-8"))
    app = cargo["workspace"]["package"]["version"]
    lock = tomllib.loads((ROOT / "clients" / "Cargo.lock").read_text(encoding="utf-8"))
    ours = {p["name"]: p["version"] for p in lock["package"] if p["name"].startswith("freefall-") and "source" not in p}
    assert ours, "no workspace crates in Cargo.lock"
    assert {name: app for name in ours} == ours


def test_the_brain_lock_holds_the_pins():
    import runpy

    runpy.run_path(str(ROOT / "scripts" / "package.py"))["check_lock"]()
