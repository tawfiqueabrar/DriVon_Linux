"""Resolve a spoken target ("the search field", "the second result") to a point.

Order, cheapest first:
1. the accessibility tree from the client (zero model cost, a few ms);
2. a grounding model on the newest frame (configurable: Gemini computer use,
   any vision model through a provider spec, or a local MLX/LM Studio server
   through `openai-compatible:` / `lmstudio:`).

The live model never sends raw coordinates it is unsure of: it names the
target and this module finds it.
"""

from __future__ import annotations

import asyncio
import re
import time
from collections import deque
from dataclasses import dataclass
from typing import Any, Awaitable, Callable

from ..capture.ring import FrameRing
from ..commands import POINTER, Command, parse_line
from ..elements import ElementStore, ElementTable
from ..providers.base import Message
from ..types import Frame

# macOS reports AX roles; the Rust clients (Windows, Linux) report plain ones
# ("button", "field": clients/windows/src/uia.rs `role`). Both are listed, or
# every spoken name missed the element tree there and went to a paid model.
TEXT_ROLES = {"AXTextField", "AXTextArea", "AXSearchField", "AXComboBox", "field", "combobox", "document"}
BUTTON_ROLES = {
    "AXButton",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXCheckBox",
    "AXRadioButton",
    "AXTab",
    "AXMenuItem",
    "button",
    "link",
    "checkbox",
    "radio",
    "tab",
    "menuitem",
}
STATIC_ROLES = {"AXStaticText", "text"}
ROLE_WORDS: dict[str, set[str]] = {
    "field": TEXT_ROLES,
    "box": TEXT_ROLES,
    "input": TEXT_ROLES,
    "textbox": TEXT_ROLES,
    "searchbox": TEXT_ROLES,
    "bar": TEXT_ROLES,
    "button": BUTTON_ROLES,
    "link": {"AXLink", "link"},
    "checkbox": {"AXCheckBox", "checkbox"},
    "answer": TEXT_ROLES,
    "tab": {"AXTab", "AXRadioButton", "tab"},
    "menu": {"AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXMenuBarItem", "menuitem"},
}
ORDINALS = {
    "first": 1,
    "1st": 1,
    "second": 2,
    "2nd": 2,
    "third": 3,
    "3rd": 3,
    "fourth": 4,
    "4th": 4,
    "fifth": 5,
    "5th": 5,
    "sixth": 6,
    "6th": 6,
    "seventh": 7,
    "eighth": 8,
    "ninth": 9,
    "tenth": 10,
    "last": -1,
}
STOP = {
    "the",
    "a",
    "an",
    "on",
    "in",
    "of",
    "to",
    "at",
    "for",
    "please",
    "that",
    "this",
    "it",
    "one",
    "item",
    "element",
    "named",
    "called",
    "labeled",
    "with",
    "list",
    "page",
    "screen",
    "window",
    "click",
    "open",
    "press",
    "tap",
}
INTERACTIVE = (
    TEXT_ROLES
    | BUTTON_ROLES
    | STATIC_ROLES
    | {"AXCell", "AXRow", "AXMenuBarItem", "AXDisclosureTriangle", "AXImage"}
    | {"cell", "row", "slider", "image"}
)


# A terminal or a remote desktop takes keys once it is clicked, but often has no
# element of its own: one inside a web page is a single picture. What does have
# the name is the "Terminal" menu, or a sentence that mentions a terminal.
KEY_SURFACE = re.compile(
    r"\b(terminals?|consoles?|shell|konsole|xterm|attackbox|command[ -]?lines?|command prompt|shell prompt|"
    r"remote desktops?|virtual machine|vm|vnc)\b",
    re.I,
)
# "Terminal menu", "terminal icon": something that is about it.
NOT_THE_SURFACE = {"button", "link", "checkbox", "tab", "menu", "icon", "launcher", "setting", "heading", "title"}
# One inside a web page, when the window in front may be a terminal itself.
IN_A_PAGE = re.compile(r"\b(web|browser|page|remote|vm|attackbox|machine|firefox|chrome)\b", re.I)
MIN_SURFACE = 200  # a canvas smaller than this, in pixels, is a drawing
LONG_TEXT = 8  # words


# What scrolls, named as a place: "the page", "left side", "question list".
PAGE = re.compile(r"\b(pages?|website|panes?|panels?|side|document|article|questions?|content|column|half)\b", re.I)
SIDES = {"left": 0.25, "right": 0.75}
LABEL_ABOVE, LABEL_FAR = 120, 260  # pixels up from a field to its label, from a button to its question


# What an address bar shows, with or without the "https://".
ADDRESS = re.compile(
    r"(?:https?://)?(?:[\w-]+\.)+[a-z]{2,}(?::\d+)?/\S+|(?:https?://)?(?:localhost|[\d.]{7,}):\d+/\S+", re.I
)
LOOK_ALIKE = str.maketrans("oil|", "0111")


def alike(url: str) -> str:
    """The site as it is, the rest with letters that look alike made one."""
    link = re.sub(r"^https?://", "", url.strip(), flags=re.I).rstrip("/").lower()
    site, _, rest = link.partition("/")
    return f"{site.removeprefix('www.')}/{rest.translate(LOOK_ALIKE)}"


def is_key_surface(target: str) -> bool:
    return bool(KEY_SURFACE.search(target)) and not NOT_THE_SURFACE & set(words(target))


def largest(candidates: list[dict], role: str) -> dict | None:
    fits = [c for c in candidates if c.get("role") == role and min(c.get("w", 0), c.get("h", 0)) > 0]
    return max(fits, key=lambda c: c["w"] * c["h"], default=None)


def inside(c: dict, x: float, y: float) -> bool:
    return c["x"] <= x < c["x"] + c["w"] and c["y"] <= y < c["y"] + c["h"]


def page_point(target: str, candidates: list[dict]) -> tuple[dict, int, int] | None:
    """Where the wheel moves the page `target` names: a point of it that no
    remote desktop, picture or second page covers."""
    page = largest(candidates, "document")
    if page is None or not PAGE.search(target):
        return None
    area = page["w"] * page["h"]
    covers = [
        c
        for c in candidates
        if c is not page
        and c.get("role") in ("document", "canvas", "terminal", "combobox")
        and c.get("w", 0) * c.get("h", 0) < area
    ]
    side = next((SIDES[w] for w in words(target) if w in SIDES), None)
    y = page["y"] + page["h"] // 2
    for part in [side] if side else [0.5, 0.25, 0.75, 0.12, 0.88]:
        x = page["x"] + int(page["w"] * part)
        if side or not any(inside(c, x, y) for c in covers):
            return page, x, y
    return None


def label_of(c: dict, candidates: list[dict]) -> str:
    """The text a person reads as the label of a field or button: the nearest
    one above it, such as the question over an answer box."""
    far = LABEL_ABOVE if c.get("role") in TEXT_ROLES else LABEL_FAR
    best, gap = "", far + 1
    for t in candidates:
        if t.get("role") not in STATIC_ROLES:
            continue
        text = candidate_text(t)
        up = c.get("y", 0) - (t.get("y", 0) + t.get("h", 0))
        beside = t.get("x", 0) < c.get("x", 0) + c.get("w", 0) and c.get("x", 0) < t.get("x", 0) + t.get("w", 0)
        if beside and -4 <= up < gap and len(words(text)) > 1:
            best, gap = text, up
    return best


def words(text: str) -> list[str]:
    out = []
    for w in re.findall(r"[a-z0-9]+", text.lower()):
        out.append(w[:-1] if len(w) > 3 and w.endswith("s") and not w.endswith("ss") else w)
    return out


@dataclass
class Found:
    x: int
    y: int
    label: str
    via: str  # "ax" | "grounder:<name>"
    ms: float
    score: float = 1.0
    role: str = ""

    def as_dict(self) -> dict[str, Any]:
        return {"x": self.x, "y": self.y, "label": self.label, "via": self.via, "ms": round(self.ms, 1)}


def candidate_text(c: dict) -> str:
    return " ".join(str(c.get(k) or "") for k in ("title", "label", "placeholder", "id", "value"))


def describe(c: dict) -> str:
    name = next((c[k] for k in ("title", "label", "placeholder", "id") if c.get(k)), "")
    return f"{c.get('role', '')} '{name}'".strip()


def score_candidate(target_words: list[str], roles: set[str] | None, c: dict, label: str = "") -> float:
    cw = set(words(candidate_text(c) + " " + label))
    if not target_words:
        s = 0.6 if roles else 0.0
    else:
        hit = sum(
            1 for w in target_words if w in cw or any(x.startswith(w) or w.startswith(x) for x in cw if len(x) > 2)
        )
        s = hit / len(target_words)
    role = c.get("role", "")
    if roles:
        s = s + 0.3 if role in roles else s * 0.5
    if role in STATIC_ROLES:
        # A sentence that mentions the word is not the thing the user means.
        s *= 0.4 if 0 < len(target_words) < 3 and len(words(candidate_text(c))) > LONG_TEXT else 0.8
    elif role not in INTERACTIVE:
        s *= 0.6
    if c.get("w", 1) <= 0 or c.get("h", 1) <= 0:
        s = 0.0
    return min(s, 1.0)


def match_ax(
    target: str, candidates: list[dict], threshold: float = 0.5, near: tuple[int, int] | None = None
) -> tuple[dict, float] | None:
    """Best AX candidate for a description, with ordinals ("second result").
    `near`: where the last click was; of buttons that are all alike, the one
    below it is meant."""
    toks = words(target)
    if not toks:  # a sign ("×", "+", "="), or a script `words` does not read: only the exact name
        name = target.strip().casefold()
        named = [c for c in candidates if name and name in (str(c.get(k) or "").casefold() for k in ("title", "label"))]
        named = [c for c in named if c.get("w", 1) > 0 and c.get("h", 1) > 0]
        named.sort(key=lambda c: c.get("role", "") not in BUTTON_ROLES)
        return (named[0], 1.0) if named else None
    ordinal = next((ORDINALS[t] for t in toks if t in ORDINALS), None)
    roles: set[str] | None = None
    for t in toks:
        if t in ROLE_WORDS:
            roles = (roles or set()) | ROLE_WORDS[t]
    content = [t for t in toks if t not in STOP and t not in ORDINALS and t not in ROLE_WORDS]
    # "the answer box for the root user question": the words are above the box.
    labelled = roles is not None and len(content) > 1
    scored = [
        (score_candidate(content, roles, c, label_of(c, candidates) if labelled and c.get("role") in roles else ""), c)
        for c in candidates
    ]
    scored = [(s, c) for s, c in scored if s > 0]
    if not scored:
        return None
    best = max(s for s, _ in scored)
    if best < threshold:
        return None
    if ordinal is None:
        # Equal matches: what sits in an open menu, popover, sheet or dialog
        # wins (it is on top; the one behind may be covered), then the higher.
        s, c = max(scored, key=lambda sc: (sc[0], bool(sc[1].get("layer")), -sc[1].get("y", 0)))
        if near and not c.get("layer") and c.get("role") in BUTTON_ROLES:
            alike = [
                b for t, b in scored if t == s and b["role"] == c["role"] and candidate_text(b) == candidate_text(c)
            ]
            below = [b for b in alike if 0 <= b["y"] - near[1] < LABEL_FAR]
            c = min(below, key=lambda b: b["y"], default=c)
        return c, s
    # Ordinals: among good matches, keep the most common role (rows of
    # results rather than the heading that also says "results"), then count
    # in reading order.
    group = [(s, c) for s, c in scored if s >= best - 0.15]
    counts: dict[str, int] = {}
    for _, c in group:
        counts[c.get("role", "")] = counts.get(c.get("role", ""), 0) + 1
    role = max(counts, key=lambda r: (counts[r], r in INTERACTIVE and r not in STATIC_ROLES))
    group = sorted(
        (c for _, c in group if c.get("role", "") == role), key=lambda c: (round(c.get("y", 0) / 8), c.get("x", 0))
    )
    if not group:
        return None
    i = len(group) - 1 if ordinal == -1 else ordinal - 1
    if i >= len(group):
        return None
    return group[i], best


class ProviderGrounder:
    """Ask a vision model for one `click X Y` line on the newest frame.

    Works with `gemini-computer-use:<model>` (native computer-use actions on
    a 0-999 grid, mapped back to frame pixels by the adapter), any provider
    that takes images, and local servers (MLX via `mlx_vlm.server` or LM
    Studio) through `openai-compatible:` / `lmstudio:` specs.
    """

    def __init__(self, spec: str, config):
        from ..providers import get_provider

        self.spec = spec
        self.provider = get_provider(spec, config)
        self.name = spec
        self.calls = 0
        self.input_tokens = 0
        self.output_tokens = 0

    async def locate(self, target: str, frame: Frame) -> tuple[int, int] | None:
        from ..commands import GRID, NORM1000, coordinate_space, grid_to_frame

        grid = coordinate_space(self.provider) == NORM1000  # e.g. Gemini models point on a 0-1000 grid
        units = (
            f"on a 0-{GRID} grid (0 0 top-left, {GRID} {GRID} bottom-right)"
            if grid
            else f"in screenshot pixels (the screenshot is {frame.width}x{frame.height})"
        )
        prompt = (
            f"Click the center of: {target}.\n"
            f'Reply with exactly one line `click X Y` {units}, or `say "not found"` if it is not visible.'
        )
        msgs = [
            Message("system", "You are a GUI grounding model. Output one command line only."),
            Message("user", prompt),
        ]
        text = ""
        self.calls += 1
        async for chunk in self.provider.stream(msgs, images=[frame], max_tokens=200):
            text += chunk
        t = getattr(self.provider, "timing", None)
        self.input_tokens += getattr(t, "input_tokens", 0) or 0
        self.output_tokens += getattr(t, "output_tokens", 0) or 0
        for line in text.splitlines():
            if grid:
                p = parse_line(line, width=GRID + 1, height=GRID + 1)
                p = grid_to_frame(p, frame.width, frame.height) if isinstance(p, Command) else p
            else:
                p = parse_line(line, width=frame.width, height=frame.height)
            if isinstance(p, Command) and p.verb in POINTER and "x" in p.args:
                return int(p.args["x"]), int(p.args["y"])
        return None


AxQuery = Callable[[], Awaitable[list[dict] | None]]
AX_POLL_S = 0.25


class Resolver:
    """Tiers: AX fuzzy match (free, ms) -> a choice question over the numbered
    AX table (Decisions API, text only) -> pixel grounder on the frame."""

    def __init__(
        self,
        ax_query: AxQuery | None,
        grounder: ProviderGrounder | None,
        frame: Callable[[], Frame | None],
        chooser=None,
        max_choices: int = 40,
        *,
        elements: ElementStore | None = None,
        ring: FrameRing | None = None,
    ):
        self.ax_query = ax_query
        self.elements = elements
        self.ring = ring  # a changed frame wakes a pending AX retry
        self.grounder = grounder
        self.frame = frame
        self.chooser = chooser  # a Decider; None disables the choice tier
        self.max_choices = max_choices
        self.addresses: deque[str] = deque(maxlen=40)  # what address bars showed
        self.field: tuple[int, int] | None = None  # the text field found last
        self.stats = {"ax": 0, "ax_choice": 0, "grounder": 0, "miss": 0}

    def _found(self, c: dict, via: str, t0: float, score: float) -> Found:
        if c.get("role") in TEXT_ROLES and c.get("role") != "document":
            self.field = int(c["x"] + c["w"] / 2), int(c["y"] + c["h"] / 2)
        elif c.get("role") not in BUTTON_ROLES:
            self.field = None
        return Found(
            int(c["x"] + c["w"] / 2),
            int(c["y"] + c["h"] / 2),
            describe(c),
            via,
            (time.perf_counter() - t0) * 1000,
            score,
            c.get("role", ""),
        )

    async def _choose(self, target: str, cands: list[dict]) -> dict | None:
        from ..decide.base import Question

        usable = [c for c in cands if c.get("w", 0) > 0 and c.get("h", 0) > 0][: self.max_choices]
        if not usable:
            return None
        # Reading order, numbered, so "second" and "below X" are answerable.
        usable.sort(key=lambda c: (round(c.get("y", 0) / 8), c.get("x", 0)))
        options = [
            f"{i + 1}. {describe(c)}" + (f" = {c['value'][:40]!r}" if c.get("value") else "")
            for i, c in enumerate(usable)
        ]
        options.append("none of these")
        q = Question(
            name="target",
            kind="choice",
            instructions=f"Elements of the app on screen, in reading order (top to bottom). Which one does the user mean by: {target!r}?",
            options=options,
        )
        try:
            async with asyncio.timeout(6):
                answers = await self.chooser.decide([q])
        except Exception:
            return None
        a = answers[0] if answers else None
        if a is None or not a.choice or a.choice == "none of these":
            return None
        p = (a.probabilities or {}).get(a.choice, a.confidence if a.confidence is not None else 1.0)
        if p is not None and p < 0.4:
            return None
        return usable[options.index(a.choice)] if a.choice in options else None

    async def _matching_table(self, target: str, previous: ElementTable | None) -> None:
        while True:
            previous = await self.elements.next_table(previous)
            if match_ax(target, list(previous.elements.values())):
                return

    async def _wait_for_retry(self, target: str, previous: ElementTable | None, delay: float, seq: int) -> None:
        """Wait up to `delay` for a reason to query AX again: a pushed table
        that matches (never act on its coordinates) or a changed screen frame
        after `seq` (public #71: the control usually appears with the frame,
        so the retry runs then instead of at the end of a fixed delay)."""
        waits = []
        if self.elements is not None:
            waits.append(self._matching_table(target, previous))
        if self.ring is not None:
            waits.append(self.ring.wait_for(lambda f: f.seq > seq and f.changed, timeout=delay))
        if not waits:
            await asyncio.sleep(delay)
            return
        tasks = [asyncio.ensure_future(w) for w in waits]
        try:
            # The table can be truncated or the client may not push one: the delay still bounds the wait.
            await asyncio.wait(tasks, timeout=delay, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for t in tasks:
                t.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    async def look(self) -> list[dict] | None:
        """The elements of the app in front. The addresses among them are kept."""
        cands = await self.ax_query()
        for c in cands or []:
            value = str(c.get("value") or "").strip()
            if c.get("role") in TEXT_ROLES and ADDRESS.fullmatch(value) and value not in self.addresses:
                self.addresses.append(value)
        return cands

    async def spelled(self, url: str) -> str:
        """`url` as the browser spells it, when only letters that look alike
        differ: a model reads "o1fp" on the screen as "01fp"."""
        if self.ax_query is not None:
            try:
                await self.look()
            except Exception:
                pass  # the link opens as it is
        for seen in reversed(self.addresses):
            if alike(seen) == alike(url):
                scheme = url.split("://")[0] + "://"
                return seen if "://" in seen else scheme + seen
        return url

    async def find_page(self, target: str) -> Found | None:
        """Where to turn the wheel for "the page" or "the left side"."""
        t0 = time.perf_counter()
        cands = await self.look() if self.ax_query is not None else None
        at = page_point(target, cands or [])
        if at is None:
            return None
        self.field = None  # what was found before moves away
        page, x, y = at
        return Found(x, y, describe(page), "ax", (time.perf_counter() - t0) * 1000, 1.0, "document")

    async def find(self, target: str, *, wait_s: float = 1.5) -> Found | None:
        """AX first (retrying briefly: the element may be about to appear),
        then the grounder."""
        t0 = time.perf_counter()
        deadline = t0 + wait_s
        cands: list[dict] | None = None
        surface = is_key_surface(target)
        while self.ax_query is not None:
            # A table can arrive while the client is answering ax.query.
            previous = self.elements.latest if self.elements is not None else None
            seq = self.ring.seq if self.ring is not None else 0  # a frame during the query wakes the retry
            cands = await self.look()
            if cands is None:  # client cannot answer AX queries
                break
            if surface:
                own = largest(cands, "terminal")
                if IN_A_PAGE.search(target) and not largest(cands, "document"):
                    break  # this terminal is not the one that is meant
                m = (own, 1.0) if own else None
            else:
                m = match_ax(target, cands, near=self.field)
            if m:
                c, s = m
                self.stats["ax"] += 1
                return self._found(c, "ax", t0, s)
            remaining = deadline - time.perf_counter()
            if remaining <= 0 or surface and largest(cands, "document"):
                break  # in a web page it will not get an element
            await self._wait_for_retry(target, previous, min(AX_POLL_S, remaining), seq)
        if cands and self.chooser is not None and not surface:
            c = await self._choose(target, cands)
            if c is not None:
                self.stats["ax_choice"] += 1
                return self._found(c, "ax+choice", t0, 0.8)
        frame = self.frame()
        if self.grounder is not None and frame is not None:
            try:
                async with asyncio.timeout(15):
                    pt = await self.grounder.locate(target, frame)
            except Exception:
                pt = None
            if pt:
                self.stats["grounder"] += 1
                return Found(
                    pt[0], pt[1], target, f"grounder:{self.grounder.name}", (time.perf_counter() - t0) * 1000, 0.7
                )
        canvas = largest(cands or [], "canvas") if surface else None
        if canvas and min(canvas["w"], canvas["h"]) >= MIN_SURFACE:
            self.stats["ax"] += 1
            return self._found(canvas, "ax", t0, 0.6)
        self.stats["miss"] += 1
        return None
