"""DriVon on a Linux desktop of its own, used the way a person uses it.

    python3 desktop.py <drivon> <folder for the pictures>

It starts a virtual screen with a window manager, starts the app, types a task
into its window, and talks to Live (a recording stands in for the microphone,
fake_openai.py for the model). Both must end up as text in the text editor,
and Live's before the talking stops. Needs: Xvfb, openbox, picom, xdotool,
xsetroot, xinput, ImageMagick, dbus, mousepad, and Python's gi with Atspi. DRIVON_TEST_PYTHON is
a Python with the brain's packages.
"""

import json
import math
import os
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
EXE, PICTURES = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
BRAIN = os.environ.get("DRIVON_TEST_PYTHON", sys.executable)
# The desktop under test has its own home: folders named by the caller (GitHub names XDG_CONFIG_HOME) would bypass it.
LEFT_OUT = (
    "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "DISPLAY",
    "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME",
)


def own_desktop() -> None:
    """Run this script again inside a session of its own."""
    home = tempfile.mkdtemp(prefix="drivon-user-")
    runtime = Path(home) / "run"
    runtime.mkdir(mode=0o700)
    env = {k: v for k, v in os.environ.items() if k not in LEFT_OUT}
    env |= {"HOME": home, "XDG_RUNTIME_DIR": str(runtime), "XDG_SESSION_TYPE": "x11", "DRIVON_OWN_DESKTOP": "1"}
    env |= {"XDG_CURRENT_DESKTOP": "GNOME", "GTK_MODULES": "", "LANG": "C.UTF-8"}
    screen = ["xvfb-run", "-a", "-s", "-screen 0 1440x900x24"]
    raise SystemExit(subprocess.run([*screen, "dbus-run-session", "--", sys.executable, *sys.argv], env=env).returncode)


def sh(*cmd: str) -> str:
    return subprocess.run(cmd, capture_output=True, text=True).stdout.strip()


def editor() -> str:
    """What is written in the text editor now."""
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    out = []

    def look(o, depth: int) -> None:
        if o is None or depth > 30:
            return
        states = o.get_state_set()
        if states.contains(Atspi.StateType.EDITABLE) and states.contains(Atspi.StateType.SHOWING):
            out.append(Atspi.Text.get_text(o, 0, -1))
        for i in range(o.get_child_count()):
            look(o.get_child_at_index(i), depth + 1)

    desk = Atspi.get_desktop(0)
    for i in range(desk.get_child_count()):
        app = desk.get_child_at_index(i)
        try:
            if app and app.get_name().lower() in ("mousepad", "gedit", "gnome-text-editor", "org.gnome.texteditor"):
                look(app, 0)
        except Exception as e:  # an app that is starting or ending
            print(f"looking again: {e}", flush=True)
    return "\n".join(out)


def window(title: str) -> bool:
    return bool(sh("xdotool", "search", "--onlyvisible", "--name", f"^{title}$"))


def real_keys(*names: str) -> None:
    """Keys from the screen's own keyboard, as a person's: xdotool's come from
    a test device, which DriVon takes for its own."""
    import ctypes as c

    x, xi, xt = c.CDLL("libX11.so.6"), c.CDLL("libXi.so.6"), c.CDLL("libXtst.so.6")
    for f in (x.XOpenDisplay, xi.XOpenDevice):
        f.restype = c.c_void_p
    x.XStringToKeysym.restype = c.c_ulong
    d = c.c_void_p(x.XOpenDisplay(None))
    ids = sh("xinput", "list", "--short").splitlines()
    own = next(int(i.split("id=")[1].split()[0]) for i in ids if "Xvfb keyboard" in i)
    device = c.c_void_p(xi.XOpenDevice(d, c.c_ulong(own)))
    for name in names:
        code = x.XKeysymToKeycode(d, c.c_ulong(x.XStringToKeysym(name.encode())))
        for down in (1, 0):
            xt.XTestFakeDeviceKeyEvent(d, device, code, down, None, 0, c.c_ulong(0))
            x.XSync(d, 0)
            time.sleep(0.06)
    x.XCloseDisplay(d)


def picture(name: str) -> None:
    subprocess.run(["import", "-window", "root", str(PICTURES / f"{name}.png")], check=False)
    print(f"picture: {name} (in front: {sh('xdotool', 'getactivewindow', 'getwindowname')!r})", flush=True)


def until(what: str, check, seconds: float = 40) -> float:
    start = time.monotonic()
    while not check():
        if time.monotonic() - start > seconds:
            picture("failed")
            shown = sh("xdotool", "search", "--onlyvisible", "--name", ".*", "getwindowname", "%@", "getwindowclassname", "%@")
            print("windows:", shown.splitlines(), flush=True)
            raise SystemExit(f"never: {what}\neditor: {editor()!r}")
        time.sleep(0.05)
    took = time.monotonic() - start
    print(f"ok: {what} ({took:.1f} s)", flush=True)
    return took


class Model:
    """The stand-in for OpenAI, answering from a script."""

    def __init__(self, script: dict):
        self.work = Path(tempfile.mkdtemp(prefix="drivon-model-"))
        self.seen = self.work / "seen"
        self.seen.mkdir()
        (self.work / "script.json").write_text(json.dumps(script | {"pictures": str(self.seen)}), encoding="utf-8")
        self.talk = self.work / "talk.pcm"
        self.talk.write_bytes(b"".join(struct.pack("<h", int(9000 * math.sin(i * 0.08))) for i in range(24000)))
        cmd = [BRAIN, HERE / "fake_openai.py", self.work / "script.json"]
        self.child = subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True)
        self.port = int(self.child.stdout.readline())

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.child.send_signal(signal.SIGKILL)
        print(self.child.stdout.read(), flush=True)

    def app(self, mode: str = "drive", **env: str | None) -> "App":
        settings = {
            "onboarded": True,
            "mode": mode,
            "drive_consent": True,
            "provider": "OpenAI",
            "live_provider": "openai-realtime:gpt-realtime-2.1",
            "consent": ["OpenAI"],
        }
        env = {"FREEFALL_OPENAI_BASE_URL": f"http://127.0.0.1:{self.port}/v1", "DRIVON_MIC_FILE": str(self.talk)} | env
        return App(settings, {"OPENAI_API_KEY": "sk-not-a-real-key"}, **env)


class App:
    """DriVon with a folder of its own, ended with the `with` block."""

    def __init__(self, settings: dict, keys: dict | None = None, **env: str | None):
        self.home = Path(tempfile.mkdtemp(prefix="drivon-"))
        if settings:
            (self.home / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        (self.home / "keys.json").write_text(json.dumps(keys or {}), encoding="utf-8")
        self.env = {**os.environ, "DRIVON_HOME": str(self.home), "DRIVON_SHOW_IN_CAPTURES": "1"}
        self.env |= {"DRIVON_KEYS_IN_FILE": "1", "DRIVON_ROOT": "1", **env}
        self.env = {k: v for k, v in self.env.items() if v is not None}

    def __enter__(self):
        self.child = subprocess.Popen([EXE], env=self.env)
        return self

    def ready(self) -> None:
        until("the brain runs", lambda: "listening on" in self.log("brain.log"))
        until("its window shows", lambda: window("DriVon"))
        time.sleep(2)

    def ask(self, text: str) -> None:
        """Type a task into the window, as a person does."""
        self.tell()
        until("its window shows", lambda: window("DriVon"))
        time.sleep(0.7)
        sh("xdotool", "type", "--delay", "15", text)
        time.sleep(0.2)
        sh("xdotool", "key", "Return")

    def history(self) -> list[dict]:
        path = self.home / "history.json"
        return json.loads(path.read_text(encoding="utf-8")) if path.exists() else []

    def done(self, title: str) -> bool:
        """The task ended well, or this says why not."""
        for t in self.history():
            if t["title"] == title and t["state"] not in ("running", "working"):
                bad = [f"{s['line']}: {s['error']}" for s in t["steps"] if not s["ok"]]
                if t["state"] != "done" or bad:
                    picture("failed")
                    raise SystemExit(f"{title}: {t['state']} {bad}")
                return True
        return False

    def tell(self, *args: str) -> None:
        subprocess.run([EXE, *args], env=self.env, check=True, timeout=20)

    def __exit__(self, *_):
        if self.child.poll() is None:
            self.child.kill()
        self.child.wait()
        for name in ("logs/app.log", "logs/brain.log", "history.json"):
            path = self.home / name
            if path.exists():
                print(f"-- {name}\n{path.read_text(encoding='utf-8', errors='replace')[-6000:]}", flush=True)
        time.sleep(1)

    def log(self, name: str) -> str:
        path = self.home / "logs" / name
        return path.read_text(encoding="utf-8", errors="replace") if path.exists() else ""


def main(use) -> None:
    PICTURES.mkdir(parents=True, exist_ok=True)
    apps = Path(os.environ["HOME"]) / ".config/openbox"
    apps.mkdir(parents=True)
    rest = [subprocess.Popen(c) for c in (["openbox"], ["picom", "--backend", "xrender"])]
    sh("xsetroot", "-solid", "#3a6ea5")
    time.sleep(1.5)
    try:
        use()
    finally:
        for p in rest:
            p.terminate()


def use() -> None:
    with App({}) as app:
        until("the first run shows", lambda: window("Welcome to DriVon"), 60)
        time.sleep(3)
        picture("1-first-run")
        app.tell("--quit")
        until("it ends when asked to", lambda: app.child.poll() is not None, 15)

    script = {
        "say": {
            "write a note": [
                'open "Text Editor"\n',
                'type "Hello from DriVon."\ndone "Your note is in the text editor."\n',
            ]
        },
        "live": [
            {"after_chunks": 50, "lines": ['type " Written while you talk."']},
            {"after_chunks": 125, "lines": ['type " And you still talk."']},
        ],
    }
    with Model(script) as model, model.app() as app:
        app.ready()
        picture("2-window")
        sh("xdotool", "type", "--delay", "20", "write a note")
        time.sleep(0.5)
        picture("3-asked")
        sh("xdotool", "key", "Return")
        until("the task opened the editor and wrote in it", lambda: "Hello from DriVon." in editor())
        time.sleep(1)
        picture("4-task-done")
        sh("xdotool", "key", "ctrl+alt+l")
        until("Live wrote while the user was talking", lambda: "Written while you talk." in editor())
        picture("5-live")
        until("Live wrote again in the same breath", lambda: "And you still talk." in editor())
        picture("6-live")
        sh("xdotool", "key", "ctrl+alt+l")
        time.sleep(2)
        picture("7-live-off")
        assert app.child.poll() is None, "the app ended on its own"
    print("desktop check: PASS")


def run(use) -> None:
    if "DRIVON_OWN_DESKTOP" not in os.environ:
        missing = [t for t in ("xvfb-run", "openbox", "picom", "xdotool", "xsetroot", "xinput", "import", "mousepad") if not shutil.which(t)]
        if missing:
            raise SystemExit(f"not installed: {', '.join(missing)}")
        own_desktop()
    main(use)


if __name__ == "__main__":
    run(use)
