"""Everyday work with DriVon on a Linux desktop: a table in LibreOffice, a sum
in a calculator, a web page, a password field, and stopping it.

    python3 everyday.py <drivon> <folder for the pictures>

As desktop.py, and it needs libreoffice-calc, gnome-calculator, zenity and
Chromium (DRIVON_TEST_CHROMIUM is its program).
"""

import http.server
import json
import os
import subprocess
import tempfile
import threading
import time
from pathlib import Path

import desktop
from desktop import Model, picture, sh, until

PAGE = b"""<!doctype html><title>Chat</title><style>body{font:18px sans-serif;margin:40px}input{font:inherit;width:400px}</style>
<h1>Chat with Mira</h1><div id=log></div><form onsubmit="add();return false"><input id=m placeholder="Write a message" autofocus>
<button>Send</button></form><script>function add(){const p=document.createElement('p');p.textContent='You: '+m.value;log.append(p);
fetch('/said',{method:'POST',body:m.value});m.value=''}</script>"""
SAID: list[str] = []


class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        time.sleep(3)  # like a page on a slow line: what is typed before it is there is lost
        self.send_response(200)
        self.send_header("content-type", "text/html")
        self.end_headers()
        self.wfile.write(PAGE)

    def do_POST(self):
        SAID.append(self.rfile.read(int(self.headers["content-length"])).decode())
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_):
        pass


def browser() -> None:
    apps = Path(os.environ["HOME"]) / ".local/share/applications"
    apps.mkdir(parents=True)
    program = os.environ["DRIVON_TEST_CHROMIUM"]
    # As slow as on a busy computer: nothing may be typed into the app in front until then.
    wait = 0 if "CI" in os.environ else 14  # GitHub's own computers are slow enough
    slow = Path(os.environ["HOME"]) / "chromium"
    slow.write_text(f'#!/bin/sh\n[ -e "$0.started" ] || sleep {wait}\ntouch "$0.started"\nexec "{program}" "$@"\n')
    slow.chmod(0o755)
    # Its own profile, which says the browser crashed: it then shows a bubble over
    # the page that is not there yet.
    profile = Path(os.environ["HOME"]) / "profile"
    (profile / "Default").mkdir(parents=True)
    (profile / "Default/Preferences").write_text('{"profile": {"exit_type": "Crashed"}}')
    flags = f"--user-data-dir={profile} --no-sandbox --no-first-run --no-default-browser-check --disable-sync --disable-search-engine-choice-screen --disable-gpu --password-store=basic"
    (apps / "chromium.desktop").write_text(
        f"[Desktop Entry]\nType=Application\nName=Chromium\nGenericName=Web Browser\nExec={slow} {flags} %U\n"
        "MimeType=x-scheme-handler/http;x-scheme-handler/https;text/html;\nStartupWMClass=chromium-browser\n"
    )
    config = Path(os.environ["HOME"]) / ".config/mimeapps.list"
    config.write_text(
        "[Default Applications]\nx-scheme-handler/http=chromium.desktop\nx-scheme-handler/https=chromium.desktop\n"
    )


def office() -> None:
    """LibreOffice without its questions of the first start."""
    user = Path(os.environ["HOME"]) / ".config/libreoffice/4/user"
    user.mkdir(parents=True)
    item = '<item oor:path="/org.openoffice.{}"><prop oor:name="{}" oor:op="fuse"><value>{}</value></prop></item>'
    items = [
        item.format("Office.Common/Misc", "FirstRun", "false"),
        item.format("Office.Common/Misc", "ShowTipOfTheDay", "false"),
        item.format("Setup/Product", "ooSetupLastVersion", "99.9"),
        item.format("Setup/Product", "LastTimeDonateShown", "4000000000"),
        item.format("Setup/Product", "LastTimeGetInvolvedShown", "4000000000"),
    ]
    names = 'xmlns:oor="http://openoffice.org/2001/registry"'
    (user / "registrymodifications.xcu").write_text(
        f'<?xml version="1.0" encoding="UTF-8"?>\n<oor:items {names}>{"".join(items)}</oor:items>\n'
    )
    # Some builds ask how the window should look, whatever is written above.
    first = subprocess.Popen(["soffice", "--calc", "--norestore"])
    until("LibreOffice started once", lambda: desktop.window(".*LibreOffice Calc"), 60)
    time.sleep(6)
    for w in sh("xdotool", "search", "--onlyvisible", "--name", "Preferred User Interface").split():
        sh("xdotool", "windowactivate", "--sync", w, "key", "Escape")
        time.sleep(1)
    w = sh("xdotool", "search", "--onlyvisible", "--name", "LibreOffice Calc").split()[0]
    sh("xdotool", "windowactivate", "--sync", w, "key", "ctrl+q")
    first.wait(30)


def dark_part(path: Path, box: list[int]) -> float:
    """How much of a part of a picture is black, 0 to 1."""
    crop = f"{box[2]}x{box[3]}+{box[0]}+{box[1]}"
    out = sh("convert", str(path), "-crop", crop, "+repage", "-colorspace", "Gray", "-threshold", "8%", "-format", "%[fx:1-mean]", "info:")  # fmt: skip
    return float(out)


def use() -> None:
    browser()
    office()
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    web = f"http://127.0.0.1:{server.server_port}/"
    end = 'done "ready"\n'
    script = {
        "say": {
            "make a table": ['open "LibreOffice Calc"\n', 'type "Item\\tPrice\\nMilk\\t2\\nBread\\t3\\n"\n' + end],
            "send mira a hello": [f'open "{web}"\n', 'type "Hello Mira, see you at 5"\npress enter\n' + end],
            "look at it": ['say "I see."\n' + end],
            "count for ever": ['type "one "\nwait 400\n'] * 50,
        },
        "heard": "look at it",
        "live": [
            {"after_chunks": 20, "lines": ['open "Calculator"']},
            {"after_chunks": 90, "lines": ['click @"7"', 'click @"×"', 'click @"6"']},
            # Its own label stands where it clicked last: it must not be in the way.
            {"after_chunks": 125, "lines": ['click @"6"']},
            {"after_chunks": 160, "lines": ["press enter"]},
        ],
    }
    with Model(script) as model, model.app(DRIVON_SHOW_IN_CAPTURES=None) as app:
        app.ready()
        app.ask("make a table")
        until("the table is typed", lambda: app.done("make a table"), 60)
        picture("1-table")

        app.ask("send mira a hello")
        until("the message is sent on the web page", lambda: SAID == ["Hello Mira, see you at 5"], 60)
        until("the task ends", lambda: app.done("send mira a hello"))
        picture("2-web")

        # Nothing of DriVon's own is in the pictures the model gets.
        secret = subprocess.Popen(["zenity", "--password", "--title=Secret"])
        until("a password is asked for", lambda: desktop.window("Secret"))
        time.sleep(1)
        sh("xdotool", "type", "hunter2")
        time.sleep(1.5)
        before = len(list(model.seen.iterdir()))
        sh("xdotool", "keydown", "ctrl", "keydown", "space")
        time.sleep(1.5)
        sh("xdotool", "keyup", "space", "keyup", "ctrl")
        until("holding the key and talking starts a task", lambda: len(list(model.seen.iterdir())) > before)
        until("the spoken task ends", lambda: app.done("look at it"))
        picture("3-password")
        where = dict(i.split("=") for i in sh("xdotool", "search", "--name", "^Secret$", "getwindowgeometry", "--shell").split())
        window = [int(where[k]) for k in ("X", "Y", "WIDTH", "HEIGHT")]
        last = max(model.seen.iterdir())
        if dark_part(last, window) < 0.03:
            raise SystemExit("the model can see the password field")
        secret.kill()

        sh("xdotool", "key", "ctrl+alt+l")
        time.sleep(10)
        picture("4-calculator")
        sh("xdotool", "key", "ctrl+alt+l")
        time.sleep(1)

        # No app named: it types into the one in front, not into DriVon's window.
        subprocess.Popen(["mousepad"])
        # In front, not only there: opening late, it would close DriVon's box while the task is typed.
        until("the text editor shows", lambda: sh("xdotool", "getactivewindow", "getwindowname").endswith(" - Mousepad"))
        time.sleep(1)
        before = len(list(model.seen.iterdir()))
        app.ask("count for ever")
        until("it works on something long", lambda: len(list(model.seen.iterdir())) >= before + 3, 20)
        desktop.real_keys("Escape", "Escape")
        until("it typed in the app in front", lambda: "one " in desktop.editor(), 5)
        until("Esc twice stops it", lambda: any(t["title"] == "count for ever" and t["state"] == "stopped" for t in app.history()), 6)  # fmt: skip
        picture("5-stopped")
        for p in sorted(model.seen.iterdir()):
            (desktop.PICTURES / p.name).write_bytes(p.read_bytes())
    print("everyday check: PASS")


if __name__ == "__main__":
    desktop.run(use)
