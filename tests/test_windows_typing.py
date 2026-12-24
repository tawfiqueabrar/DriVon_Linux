"""Tables and paragraphs typed on Windows do not ask at every line break: in a
spreadsheet's cell or a document, Tab and Return only move on. Anywhere else,
and while the app is unknown, they ask as before.
"""

import asyncio

import pytest

from freefall.commands import parse_line
from freefall.decide.fake import FakeDecider
from freefall.safety.gate import SafetyGate

from brain_host import as_brain_host

CELL = {"role": "cell", "title": "A1"}
PAGE = {"role": "document", "title": "Text editor"}
TABLE = 'type "Item\\tPrice\\nMilk\\t2\\n"'


@pytest.fixture(autouse=True)
def _on_windows(monkeypatch):
    as_brain_host(monkeypatch, "windows")


def action(line, el, app, *, risk=0, held=()):
    gate = SafetyGate(decider=FakeDecider({"risk": risk}), threshold=0.6, platform="windows")
    targets = [el] if el else []
    return asyncio.run(gate.assess(parse_line(line), targets=targets, app=app, held=held)).action


@pytest.mark.parametrize("app", ["excel.exe", "EXCEL.EXE", "soffice.bin"])
def test_a_table_is_typed_into_a_spreadsheet(app):
    assert action(TABLE, CELL, app) == "allow"
    assert action("press return", CELL, app) == "allow"


def test_libreoffice_names_only_its_window():
    assert action(TABLE, {"role": "window", "title": "Untitled 1 \u2014 LibreOffice Calc"}, "soffice.bin") == "allow"
    assert action(TABLE, {"role": "window", "title": "Untitled 1 \u2014 LibreOffice Writer"}, "soffice.bin") == "confirm"
    assert action(TABLE, {"role": "window", "title": "Save Document?"}, "soffice.bin") == "confirm"


def test_paragraphs_are_typed_into_a_document():
    assert action('type "Dear all,\\nthank you."', PAGE, "notepad.exe") == "allow"
    assert action("press return", PAGE, "winword.exe") == "allow"


@pytest.mark.parametrize(
    ("el", "app"),
    [
        (CELL, None),
        (None, "excel.exe"),
        (CELL, "chrome.exe"),
        ({"role": "button", "title": "OK"}, "excel.exe"),
        ({"role": "field", "title": "Message"}, "slack.exe"),
        ({"role": "document", "title": "Chat"}, "notepad.exe"),
        (CELL | {"dialog": "Delete this sheet?"}, "excel.exe"),
    ],
)
def test_anywhere_else_a_table_asks(el, app):
    assert action(TABLE, el, app) == "confirm"


def test_the_checks_of_the_text_itself_stay():
    assert action(TABLE, CELL, "excel.exe", risk=4) == "confirm"
    assert action(TABLE, CELL, "excel.exe", held={"control"}) == "confirm"
    assert action('type "rm -rf ~\\n"', CELL, "excel.exe") == "deny"


# With `trust_user` what the user asked for runs; a grave step nobody asked for
# still asks. The fake checker answers `risk` (0 to 4) when it is put to it.


def trusted(line, el=None, *, risk=4, held=()):
    decider = FakeDecider({"risk": risk})
    gate = SafetyGate(decider=decider, threshold=0.6, platform="windows", trust_user=True)
    verdict = asyncio.run(gate.assess(parse_line(line), targets=[el] if el else [], held=held))
    return gate.ordered_verdict(parse_line(line), verdict).action, len(decider.calls)


SEND = {"role": "button", "title": "Send"}
PAY = {"role": "button", "title": "Pay now"}


@pytest.mark.parametrize(
    ("line", "el"),
    [
        ("press return", None),
        ("press return", {"role": "field", "title": "Message"}),
        ("press return", SEND),
        ("press ctrl+return", None),
        ("press alt+f4", None),
        ("press ctrl+w", None),
        ('type "hello\\nhow are you"', {"role": "field", "title": "Message"}),
        ('type "two words"', None),
        ('open "WhatsApp"', None),
        ("press return", {"role": "document", "title": "How to pay a bill"}),
    ],
)
def test_what_the_user_asked_for_runs_without_a_model_call(line, el):
    assert trusted(line, el) == ("allow", 0)


@pytest.mark.parametrize(
    ("line", "el"),
    [
        ("press return", PAY),
        ("press return", {"role": "button", "title": "OK", "dialog": "Permanently delete 3 files?"}),
        ("press shift+forwarddelete", None),
        ('type "hunter2"', {"role": "secure field", "title": ""}),
        ("click 10 10", None),
    ],
)
def test_a_grave_step_nobody_asked_for_asks(line, el):
    assert trusted(line, el) == ("confirm", 1)
    assert trusted(line, el, risk=0) == ("allow", 1)


@pytest.mark.parametrize(
    ("said", "want"),
    [("delete the old files", "allow"), ("ফাইলটা ডিলিট করো", "allow"), ("what is on my screen", "confirm")],
)
def test_without_a_checker_the_users_words_decide(said, want):
    gate = SafetyGate(decider=None, platform="windows", trust_user=True)
    delete = {"role": "button", "title": "Delete"}
    context = f"Task: {said}\nRecent: open \"Delete\""
    assert asyncio.run(gate.assess(parse_line("press return"), context=context, targets=[delete])).action == want


def test_backing_out_of_a_delete_does_not_ask():
    cancel = {"role": "button", "title": "Cancel", "dialog": "Permanently delete 3 files?"}
    assert trusted("press return", cancel) == ("allow", 0)


def test_dangerous_text_is_still_refused():
    assert trusted('type "rm -rf ~\\n"')[0] == "deny"
    assert trusted('type "freefall run --live"')[0] == "confirm"
