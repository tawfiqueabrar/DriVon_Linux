<p align="center"><img src="clients/app/icon.svg" width="96" alt=""></p>
<h1 align="center">DriVon</h1>
<p align="center"><b>Talk to your Linux PC, and it does the work while you are still talking.</b></p>

<p align="center">
  <a href="https://github.com/tawfiqueabrar/DriVon_Linux/releases/latest"><img src="https://img.shields.io/github/v/release/tawfiqueabrar/DriVon_Linux?label=release&color=2F4DF5" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/Linux-x86__64-2F4DF5" alt="Linux, x86_64">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-2F4DF5" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="https://github.com/tawfiqueabrar/DriVon_Linux/releases/latest/download/DriVon-Linux-x64.deb"><img src="https://img.shields.io/badge/Download-DriVon%20for%20Linux-2F4DF5?style=for-the-badge" alt="Download DriVon for Linux"></a>
</p>

<p align="center"><a href="https://getdrivon.vercel.app">Website</a></p>

DriVon sees your screen, listens while you speak, and clicks and types for you.
Say "open the spreadsheet and make a list with milk and bread", and in Live it starts
before you finish the sentence. It is free and open source. You bring a key for
the model you like; Google's Gemini has a free tier.

![DriVon typed this table into LibreOffice Calc on Linux](docs/images/spreadsheet.png)

## Features

- **Acts while you talk.** Live listens all the time and works during your
  sentence, not after it.
- **Three ways to ask.** Live, hold a shortcut and talk, or type.
- **Works in your apps.** It opens and closes apps, types, clicks buttons,
  fills in tables, uses web pages, saves files and sends chats.
- **Does not ask back.** What you tell it to do is approved. See
  [when it asks](#when-it-asks).
- **Your choice of model.** Gemini, OpenAI, Anthropic, OpenRouter, DeepSeek, a
  model on your own PC, or your ChatGPT plan.
- **Always yours to stop.** Press Esc twice, or touch the mouse in Drive.
- **Shows what it does.** A small arrow next to your pointer says if it is
  listening, thinking, working or done. History keeps every task and step.
- **Remembers what you ask it to**, and can read its answers aloud.
- **One app only, if you like.** In Private mode it sees and uses a single app.
- **Private by design.** Keys stay in your keyring, nothing is sent before you
  agree, and nothing goes to the makers of DriVon.
- **At home on Linux.** An icon in the panel, starting when you sign in,
  shortcuts you can change, and terminal commands.

## Contents

- [Install](#install)
- [Use it](#use-it)
- [Commands](#commands)
- [Options](#options)
- [Models and keys](#models-and-keys)
- [What leaves your PC](#what-leaves-your-pc)
- [If something goes wrong](#if-something-goes-wrong)
- [How it works](#how-it-works)
- [Build it](#build-it)
- [Help and contributing](#help-and-contributing)

## Install

You need a 64-bit PC (x86_64) with a desktop, a microphone for talking to it,
and a key for one model. A [Gemini key](https://aistudio.google.com/apikey) has
a free tier and runs everything, Live included.

**Ubuntu 22.04 or later, Linux Mint 21 or later, Debian 12 or later**

Download
[DriVon-Linux-x64.deb](https://github.com/tawfiqueabrar/DriVon_Linux/releases/latest/download/DriVon-Linux-x64.deb)
and open it, or:

```sh
sudo apt install ./DriVon-Linux-x64.deb
```

**Other distributions** (glibc 2.35 or later)

Install WebKitGTK 4.1, GTK 3, PipeWire, AT-SPI and espeak-ng from your
distribution first. On Fedora: `sudo dnf install webkit2gtk4.1 gtk3
pipewire-libs at-spi2-core espeak-ng`. Then download
[DriVon-Linux-x64.tar.gz](https://github.com/tawfiqueabrar/DriVon_Linux/releases/latest/download/DriVon-Linux-x64.tar.gz),
unpack it and run `./install.sh` in its folder. It installs for your user only,
without root.

To check a download first, compare `sha256sum` with `SHA256SUMS.txt` on the
[release page](https://github.com/tawfiqueabrar/DriVon_Linux/releases/latest).

**X11 or Wayland?** DriVon works best in an X11 (Xorg) session, where it is
tested. On Wayland it is experimental: the desktop asks you to share the
screen and allow control, Esc twice cannot be seen (use the Stop button), and
some desktops do not offer what DriVon needs. `echo $XDG_SESSION_TYPE` says
which one you have. If your login screen has a gear, choose "Xorg" or "X11"
there.

Start **DriVon** from your apps. It opens its setup, four short steps:

| 1. Model | 2. Permissions |
| --- | --- |
| Pick who does the thinking and paste its key. The page after it names every company that gets your screen or voice. Nothing is sent before you agree. | Allow the microphone, and pick how DriVon acts. **Drive** suits everyday work such as spreadsheets and chats. |
| ![Pick your model](docs/images/setup-model.png) | ![Permissions](docs/images/setup-permissions.png) |

| 3. Voice | 4. Try it |
| --- | --- |
| See the keys to hold or press, and pick the language you speak. | Say your first task. |
| ![Voice](docs/images/setup-voice.png) | ![Try it](docs/images/setup-try.png) |

DriVon then waits as an icon in the panel. On a desktop without such icons
(GNOME on some distributions), start DriVon again to open its window. To
update, install a newer package: your settings and keys stay. To remove it, run
`sudo apt remove drivon`, or `./uninstall.sh` if you used the tar.gz.

## Use it

| Press | To |
| --- | --- |
| **Ctrl + Alt + L** | turn Live on or off: it listens all the time and acts while you talk |
| **Ctrl + Space** (hold) | say one task, then let go |
| **Ctrl + Shift + Space** | open DriVon and type a task |
| **Esc** twice | stop everything |

| Type or hold to talk | Live |
| --- | --- |
| ![The DriVon window](docs/images/window.png) | ![Live is on, with the words it heard](docs/images/live.png) |

The blue and lime arrow next to your pointer shows what DriVon is doing:
listening, thinking, working or done.

### Three ways to act

- **Drive** uses the real mouse and keyboard, so it works in every app. Touch
  the mouse to take over.
- **Background** presses buttons and fills in fields while you keep your mouse
  and keyboard. It reaches only what an app offers to accessibility tools, and
  shortcuts such as Ctrl+S do not work this way.
- **Dry-run** only shows what it would do.

### When it asks

DriVon does what you tell it without asking back: opening and closing apps,
typing, sending a chat. It asks only before it pays, deletes or uses a password
when you did not ask for that, for example because a web page told it to, and
before it types a command that weakens your system's own protection. It refuses
to type known commands that wipe a disk or a folder.

To confirm every send, delete and purchase yourself, turn on **Ask me before
every risky step** in Settings, Safety.

## Commands

### Things to say or type

Say it in your own words, in one sentence or several steps:

| To | Say, for example |
| --- | --- |
| Open and close apps | "Open Firefox." "Close the text editor." |
| Look something up | "Open Firefox and look up the weather for tomorrow." |
| Choose the browser | "Open tryhackme.com in Firefox." Without a name it uses the browser you are in. |
| Run a command | "Click inside the terminal, type ls dash la and press enter." |
| Write | "Open the text editor and write a thank-you note to my teacher." |
| Fill in a table | "Open Calc and make a list with milk 2 and bread 3." |
| Send a chat | "Open Telegram and tell Sara I am on my way." |
| Work on what you see | "Click Save." "Summarise this page." |
| Remember something | "Remember that I sign my emails with Best, Sam." |

These short commands, held to talk or typed, run at once, without waiting for
a model:

| Say | Does |
| --- | --- |
| open *app or folder* | opens it, such as "open downloads" |
| scroll down, scroll up 5, page down, scroll up 2 pages | scrolls |
| again, a little more, another page | scrolls the same way again |
| click, double click, right click | clicks where the pointer is |
| type *words* | types them |
| press *keys* | presses them, such as "press ctrl+s" |
| next tab, previous tab, zoom in, zoom out, undo | does that in the app in front |
| find, go back, go forward, reload, new tab | does that in a web browser |

### In a terminal

| Command | Does |
| --- | --- |
| `drivon` | starts DriVon, or opens its window if it runs |
| `drivon --hidden` | starts it without a window |
| `drivon --live` | turns Live on or off |
| `drivon --stop` | stops everything it is doing |
| `drivon --quit` | ends DriVon |
| `drivon --version` | shows the version |

You can give any of them a shortcut in your desktop's keyboard settings. That
also helps where a desktop does not let DriVon set its own.

## Options

Open Settings with the gear in the DriVon window.

| Page | What you can change |
| --- | --- |
| General | how it acts, the companion arrow, starting when you sign in |
| Voice | spoken replies, the voice and its speed, the microphone, your language |
| Models | the model, the Live model and your keys |
| Safety | asking before every risky step, and Private mode, where DriVon sees and uses one app only |
| Shortcuts | the three key combinations |
| Privacy | who gets your data, taking your agreement back, what DriVon remembers |

The clock button in the DriVon window opens History: every task, each step it
took and how long it needed.

## Models and keys

| Model | Tasks | Live | Key |
| --- | --- | --- | --- |
| Gemini | yes | yes | [Google AI Studio](https://aistudio.google.com/apikey), free tier |
| OpenAI | yes | yes | [OpenAI](https://platform.openai.com/api-keys) |
| OpenRouter, Anthropic, DeepSeek | yes | no | from each company |
| Local | yes | no | none, runs on your PC with [Ollama](https://ollama.com/download) |
| ChatGPT plan | yes | no | none, uses the Codex CLI you signed in to |

Hold to talk needs a Gemini or an OpenAI key as well, to turn your voice into
text: there is no speech model built in.

## What leaves your PC

| What | When | Who gets it |
| --- | --- | --- |
| Pictures of your screen and the text of the app you use | while a task or Live runs | the company whose model you picked |
| Your voice | while you hold the shortcut, or while Live is on | the company that turns it into text, or the Live model's company |
| Your keys | with each request | only the company each key belongs to |

DriVon names these companies and waits for your yes before anything is sent.
Keys are kept in your keyring (GNOME Keyring or KWallet), or, without one, in a
file only you can read. Private mode, in Settings, Safety,
limits DriVon to one app. With the Local model, tasks you type stay on your PC.
[SECURITY.md](SECURITY.md) has the details and the limits.

## If something goes wrong

| You see | Try |
| --- | --- |
| It cannot hear you | Check the input in your sound settings. Then pick the microphone in Settings, Voice. |
| "Live is out of quota" | The key is over its limit. Wait a little, or use a key with more quota. |
| Nothing happens in an app | Switch to **Drive**. Some apps ignore Background. |
| It cannot find buttons in Chrome, or another Chromium app | Start that app after DriVon, or with `--force-renderer-accessibility`. |
| It cannot see or click on Wayland | Choose an X11 (Xorg) session at the login screen. |
| A shortcut does nothing | Another program uses it. Pick a different one in Settings, Shortcuts. |
| Anything else | Settings, About, **Open the logs**, and open an [issue](https://github.com/tawfiqueabrar/DriVon_Linux/issues). Look through a log for private text before you share it. |

## How it works

```mermaid
flowchart LR
    Y[You: voice or text] --> B
    S[Screen and app text] --> B
    B[Brain<br/>plans one step at a time] <--> M[The model you picked]
    B --> G{Safety check}
    G -->|each step, as it is written| A[DriVon acts<br/>mouse, keyboard, apps]
    A -->|fresh picture| S
    Y -.->|Esc twice| A
```

`drivon` (Rust) has the windows, the companion, screen capture, sound and
input. The brain (Python, inside the package) plans, checks and talks to the
model. The two speak over a connection that stays on your PC.

| Folder | Holds |
| --- | --- |
| `clients/app` | the DriVon app: its engine, the overlay, the Linux side and the screens (`ui`) |
| `clients/linux`, `clients/core` | screen capture, AT-SPI and input, and the shared client code |
| `scripts/package.py`, `packaging` | the .deb and the .tar.gz |
| `src/freefall` | the brain |
| `protocol` | what the two say to each other |

## Build it

You need Rust 1.92 or later, Python 3.13 and PipeWire 1.0 or later. On Ubuntu
24.04 or Debian 13:

```sh
sudo apt install build-essential pkg-config clang libgtk-3-dev libwebkit2gtk-4.1-dev \
  libasound2-dev libpipewire-0.3-dev libdbus-1-dev at-spi2-core espeak-ng
```

```sh
python3.13 -m venv .venv && .venv/bin/pip install -e ".[dev]"
export DRIVON_PYTHON=$PWD/.venv/bin/python
cargo run --manifest-path clients/Cargo.toml -p freefall-app

# the packages, in dist/
cargo build --release --manifest-path clients/Cargo.toml -p freefall-app
python3 scripts/package.py all clients/target/release/drivon dist
```

A package built this way needs the glibc of your system or a newer one. The
released ones are linked with Zig for older systems too, as
`.github/workflows/linux.yml` shows.

Tests:

```sh
.venv/bin/python -m pytest
DRIVON_TEST_PYTHON=$DRIVON_PYTHON cargo test --manifest-path clients/Cargo.toml --workspace
```

`clients/app/tests/desktop.py` and `everyday.py` use the built app on a virtual
X11 desktop, with a scripted model and a recorded voice: a text editor, a
spreadsheet, a chat page, a password field and a calculator.
`.github/workflows/linux.yml` runs the tests, builds the packages, then
installs the .deb on Ubuntu 22.04 and 24.04 and uses it. A tag such as `v0.1.0` runs all of that,
and only if it passes puts the packages on the Releases page.

## Help and contributing

Questions, bugs and ideas are welcome as
[issues](https://github.com/tawfiqueabrar/DriVon_Linux/issues). For a change, see
[CONTRIBUTING.md](CONTRIBUTING.md). Report a security problem privately, as
[SECURITY.md](SECURITY.md) says, and never post a key or a log with private
text.

## Licence and thanks

MIT, see [LICENSE](LICENSE). Copyright (c) 2026 Freefall contributors.

DriVon is built on [Freefall](https://github.com/walidboulanouar/freefall), the
open-source screen and voice agent. It uses Freefall's brain, with its
own Linux app, look and setup.
