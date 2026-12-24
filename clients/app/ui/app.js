"use strict";
// Every page of the app. The engine sends its state; a page draws it and
// sends back what the user asks for. All text goes in as text, never as HTML.

const page = location.hash.slice(1) || "popover";
const app = document.getElementById("app");
const S = {};
// What only this page knows: fields being typed in, the open pane.
const L = { pane: "General", step: 0, draft: {}, open: null, drive: false, record: null };
let ready = false;
let dirty = false;

function send(what, more) {
  window.ipc.postMessage(JSON.stringify({ do: what, ...more }));
}
const set = (key, value) => send("set", { key, value });

function h(tag, attrs, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (k === "class") e.className = v;
    else if (k === "value") e.value = v;
    else e.setAttribute(k, v === true ? "" : v);
  }
  for (const c of kids.flat(3)) if (c !== null && c !== undefined && c !== false) e.append(c);
  return e;
}

const PATHS = {
  gear: "M12 8.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7zM19 12l2-1.2-1.8-3.2-2.2.8a7 7 0 0 0-1.6-1L15 5h-3.6L11 7.400a7 7 0 0 0-1.600 1l-2.200-.8L5.400 10.800 7.300 12l-1.900 1.200 1.800 3.200 2.200-.8a7 7 0 0 0 1.600 1l.4 2.400H15l.4-2.400a7 7 0 0 0 1.600-1l2.200.8 1.800-3.200z",
  mic: "M12 3a3 3 0 0 0-3 3v5a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zM5.500 11a6.500 6.500 0 0 0 13 0M12 17.500V21",
  stop: "M8 8h8v8H8z",
  send: "M12 19V5M6 11l6-6 6 6",
  check: "M5 12.500l4.500 4.500L19 7.500",
  clock: "M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16zM12 8v4l3 2",
};
function icon(name) {
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  s.setAttribute("viewBox", "0 0 24 24");
  s.setAttribute("aria-hidden", "true");
  const p = document.createElementNS("http://www.w3.org/2000/svg", "path");
  p.setAttribute("d", PATHS[name]);
  s.append(p);
  return s;
}

const btn = (label, onclick, kind = "", more) => h("button", { class: `btn ${kind}`, onclick, "data-id": label, ...more }, label);
const link = (label, onclick) => h("button", { class: "link", onclick, "data-id": label }, label);
const toggle = (label, on, change) =>
  h("button", { class: "switch", role: "switch", "aria-checked": String(!!on), "aria-label": label, "data-id": label, onclick: () => change(!on) });
const segments = (label, options, now, pick) =>
  h("div", { class: "seg", role: "radiogroup", "aria-label": label },
    options.map(([v, name]) => h("button", { role: "radio", "aria-checked": String(v === now), "data-id": label + v, onclick: () => pick(v) }, name)));
const choose = (label, options, now, pick) =>
  h("select", { "aria-label": label, "data-id": label, onchange: (e) => { const v = e.target.value; e.target.blur(); pick(v); } },
    options.map(([v, name]) => h("option", { value: v, selected: v === now }, name)));
// A field that keeps what is typed in it while the page is drawn again.
function field(id, attrs, now = "") {
  return h("input", { type: "text", spellcheck: "false", autocomplete: "off", "data-id": id, ...attrs,
    value: L.draft[id] ?? now, oninput: (e) => { L.draft[id] = e.target.value; attrs.typed?.(); } });
}

const MODES = [["dry-run", "Dry-run"], ["background", "Background"], ["drive", "Drive"]];
const MODE_TEXT = {
  "dry-run": "Plans every step and shows it. Never clicks or types.",
  background: "Presses buttons and fills fields only. Your mouse and keyboard stay yours.",
  drive: "Uses your real mouse and keyboard. Works in every app. Touch either one to take over.",
};
function pickMode(m) {
  if (m === "drive" && !S.settings.drive_consent) { L.drive = true; draw(); return; }
  L.drive = false;
  send("mode", { mode: m });
}
// New users start in Drive, so they are asked before it is used.
const driveAsk = () => (L.drive || (S.settings.mode === "drive" && !S.settings.drive_consent)) && h("div", { class: "note ask stack" },
  h("p", {}, "In Drive, DriVon moves your real mouse and types on your real keyboard. Moving the mouse or pressing a key takes over, and Esc twice stops everything."),
  h("div", { class: "row" },
    btn("Allow Drive", () => { L.drive = false; send("mode", { mode: "drive", agree: true }); }, "main"),
    btn("Not now", () => { L.drive = false; if (S.settings.mode === "drive") send("mode", { mode: "background" }); draw(); })));

const ms = (v) => (v === null || v === undefined ? "–" : v < 10 ? v.toFixed(1) : Math.round(v).toLocaleString());

// ------------------------------------------------------- above the clock

function popover() {
  const s = S.settings;
  const t = S.task;
  const working = t || ["Thinking", "Working"].includes(S.label);
  const ask = () => {
    const text = (L.draft.ask || "").trim();
    if (!text) return;
    L.draft.ask = "";
    send("ask", { text });
    draw();
  };
  const status = { off: "Off", starting: "Starting", ready: "Ready", failed: "Not running" }[S.status];
  const keyFor = S.needs_key && S.providers.find((p) => p.key === S.needs_key);
  return h("div", { class: "popover" },
    h("div", { class: "row" },
      h("img", { class: "logo", src: "icon.png", alt: "" }),
      h("span", { class: "name grow" }, "DriVon"),
      h("span", { class: "dot " + S.status }), h("span", { class: "dim small" }, status),
      h("button", { class: "icon", "aria-label": "History", title: "History", onclick: () => send("show", { page: "history" }) }, icon("clock")),
      h("button", { class: "icon", "aria-label": "Settings", title: "Settings", onclick: () => send("show", { page: "settings" }) }, icon("gear"))),

    S.status === "failed" && h("div", { class: "note bad stack" }, h("p", { class: "pick" }, S.why),
      h("div", { class: "row" }, btn("Try again", () => send("retry")), link("Open the logs", () => send("logs")))),

    S.consent && h("div", { class: "note ask stack" },
      h("h3", {}, S.consent.live ? "Before Live starts" : "Before the first task"),
      h("p", {}, S.consent.text),
      h("div", { class: "row" }, btn("Agree", () => send("consent", { on: true }), "main"), btn("Not now", () => send("consent", { on: false })))),

    S.confirm && h("div", { class: "note ask stack" },
      h("h3", {}, "DriVon asks first"), h("p", { class: "pick" }, S.confirm),
      h("div", { class: "row" }, btn("Allow", () => send("approve"), "main"), btn("No", () => send("deny")))),

    keyFor && !S.consent && h("div", { class: "note stack" },
      h("p", {}, `${keyFor.name} needs a key before DriVon can work.`),
      h("div", {}, btn("Add a key", () => send("show", { page: "settings" }), "main"))),

    h("form", { class: "askbar", onsubmit: (e) => { e.preventDefault(); ask(); } },
      field("ask", { placeholder: "Ask DriVon to do something", "aria-label": "Ask DriVon to do something", typed: () => {
        const full = !!L.draft.ask;
        if (full !== L.full) { L.full = full; draw(); }
      } }),
      L.draft.ask
        ? h("button", { class: "mic", type: "submit", "aria-label": "Send" }, icon("send"))
        : h("button", { class: "mic " + (S.listening ? "on" : ""), type: "button", "aria-label": S.listening ? "Stop listening" : "Talk",
            onclick: () => send("talk") }, icon(S.listening ? "stop" : "mic"))),
    h("div", { class: "row small dim" }, h("span", { class: "grow" }, S.listening ? "Listening. Press again when you are done." : "Or hold the shortcut and talk"),
      h("kbd", {}, S.shortcuts.talk)),

    h("button", { class: "live " + (S.live ? "on" : ""), "aria-pressed": String(S.live), onclick: () => send("live", { on: !S.live }), "data-id": "live" },
      h("span", { class: "bars" }, h("i"), h("i"), h("i")),
      h("span", { class: "grow" },
        h("b", {}, S.live ? (S.live_on ? "Live is on" : "Starting Live") : "Start Live"),
        h("span", { class: "dim small" }, S.live ? (S.heard || "Keep talking. It acts while you speak.") : "It listens all the time and acts while you talk.")),
      S.live ? h("span", { class: "small" }, "Stop") : h("kbd", {}, S.shortcuts.live)),

    h("div", {}, segments("Mode", MODES, S.mode, pickMode),
      h("p", { class: "small dim", style: "margin-top:6px" }, s.provider === "Demo" ? "The demo model only plans. Pick another model in Settings." : MODE_TEXT[S.mode])),
    driveAsk(),

    working && h("div", { class: "card stack" },
      h("div", { class: "row" },
        h("div", { class: "grow" }, h("h3", { class: "pick" }, t ? t.title : S.label), h("span", { class: "small dim" }, S.detail || S.label || "Working")),
        btn("Stop", () => send("stop"), "stop")),
      t && t.steps.length > 0 && h("div", { class: "steps", "data-scroll": "steps" }, t.steps.slice(-8).map((x) =>
        h("div", { class: "step" }, h("code", { title: x.error || x.line }, x.line),
          h("span", { class: x.ok ? "dim" : "warn" }, x.ok ? (x.clocks[3] === null ? "done" : `${ms(x.clocks[3])} ms`) : "refused"))))),

    S.problem && h("div", { class: "note bad row" }, h("p", { class: "grow pick" }, S.problem), link("Close", () => send("dismiss"))),
    S.note && h("div", { class: "note row" }, h("p", { class: "grow" }, S.note), link("Close", () => send("dismiss"))),
    S.answer && h("div", { class: "card stack" },
      h("div", { class: "answer pick", "data-scroll": "answer" }, S.answer),
      h("div", { class: "row small" }, link("Copy", () => send("copy")), link("Type it into my app", () => send("insert")), h("span", { class: "grow" }), link("Close", () => send("dismiss")))),
  );
}

// ------------------------------------------------------------- settings

const item = (name, about, control, side) =>
  h("div", { class: "item" }, h("div", {}, h("b", {}, name), about && h("p", { class: "small dim" }, about)), h("div", { class: side === false ? "" : "side" }, control));
const flag = (name, about, key) => item(name, about, toggle(name, S.settings[key], (v) => set(key, v)), false);

function keyRow(p) {
  const note = S.key_note?.name === p.key && S.key_note;
  const id = "key" + p.key;
  const save = () => { const value = L.draft[id]; if (value) { L.draft[id] = ""; send("save_key", { name: p.key, value }); draw(); } };
  return h("div", { class: "keyrow" },
    h("div", { class: "row" }, h("b", {}, p.name), S.keys[p.key] && h("span", { class: "good small" }, "Key saved"), h("span", { class: "grow" }),
      link("Get a key", () => send("link", { url: p.key_url })), S.keys[p.key] && link("Delete", () => send("delete_key", { name: p.key }))),
    h("form", { class: "row", onsubmit: (e) => { e.preventDefault(); save(); } },
      field(id, { type: "password", placeholder: S.keys[p.key] ? "Paste a new key to replace it" : "Paste the key here", "aria-label": `${p.name} key` }),
      h("button", { class: "btn", type: "submit" }, "Save")),
    note && h("p", { class: "small " + (note.ok ? "good" : "warn"), role: "status" }, note.text),
    S.unchecked === p.key && h("div", {}, btn("Save it anyway", () => send("save_unchecked"))));
}

function providerPick() {
  const now = S.providers.find((p) => p.name === S.settings.provider) || S.providers[0];
  return [
    item("Model", now.hint, choose("Model provider", S.providers.map((p) => [p.name, p.name]), now.name, (v) => { delete L.draft.model; set("provider", v); })),
    item("Model name", `Leave it empty for ${now.default_model}.`,
      field("model", { placeholder: now.default_model, "aria-label": "Model name", onchange: (e) => { const v = e.target.value; delete L.draft.model; set("model", v); } }, S.settings.model)),
  ];
}

function shortcut(name, about, key) {
  const now = L.record === key;
  return item(name, about, h("button", {
    class: "btn", style: "width:100%", "data-id": key, onclick: () => { L.record = key; draw(); },
    onblur: () => { if (L.record === key) { L.record = null; later(); } },
    onkeydown: (e) => {
      if (L.record !== key) return;
      e.preventDefault();
      if (["Control", "Shift", "Alt", "Meta"].includes(e.key)) return;
      L.record = null;
      if (e.key === "Escape") { draw(); return; }
      const names = { Space: "space", ArrowLeft: "left", ArrowRight: "right", ArrowUp: "up", ArrowDown: "down", PageUp: "pageup", PageDown: "pagedown", ScrollLock: "scrolllock" };
      const k = names[e.code] || e.code.replace(/^(Key|Digit)/, "").toLowerCase();
      set(key, [e.ctrlKey && "ctrl", e.altKey && "alt", e.shiftKey && "shift", e.metaKey && "win", k].filter(Boolean).join("+"));
      draw();
    },
  }, now ? "Press the new keys" : S.shortcuts[key.replace("_key", "")]));
}

const PANES = {
  General: () => [
    item("How it acts", MODE_TEXT[S.settings.mode], segments("Mode", MODES, S.settings.mode, pickMode)),
    driveAsk(),
    flag("Show the companion", "The blue and lime arrow next to your pointer that says what DriVon is doing.", "show_companion"),
    flag("Companion follows the pointer", null, "follow_pointer"),
    flag("Start when I sign in", "DriVon waits in the panel, out of your way.", "autostart"),
  ],
  Voice: () => [
    flag("Live speaks its replies", "Use headphones if you can: while it speaks through speakers, DriVon does not listen.", "live_voice"),
    flag("Read other replies aloud", "With a voice of this computer (eSpeak NG).", "speak_replies"),
    item("Voice", null, h("div", { class: "row" }, choose("Voice", [["", "System default"], ...S.voices.map((v) => [v, v])], S.settings.voice, (v) => set("voice", v)),
      btn("Try", () => send("try_voice")))),
    item("Speed", null, choose("Speed", [["0.8", "Slower"], ["1", "Normal"], ["1.2", "Faster"], ["1.5", "Fastest"]], String(S.settings.voice_rate), (v) => set("voice_rate", Number(v)))),
    item("Microphone", null, choose("Microphone", [["", "System default"], ...S.mics.map((v) => [v, v])], S.settings.microphone, (v) => set("microphone", v))),
    item("Language you speak", "For push to talk. Live understands any language.", choose("Language", S.languages, S.settings.voice_language, (v) => set("voice_language", v))),
  ],
  Models: () => [
    ...providerPick(),
    item("Live model", "Listens and acts while you talk. Needs its own company's key.", choose("Live model", S.live_models, S.settings.live_provider, (v) => set("live_provider", v))),
    h("h3", { style: "margin-top:18px" }, "Keys"),
    h("p", { class: "small dim" }, "Kept in this computer's password store, and sent only to the company each one belongs to."),
    S.providers.filter((p) => p.key).map(keyRow),
  ],
  Safety: () => [
    flag("Ask me before every risky step", "Off: DriVon does what you tell it without asking. It asks only before it pays, deletes or uses a password that you did not ask for.", "ask_first"),
    item("Private mode", "Name one open app, such as Text Editor. DriVon then sees and uses only that app. Empty means the whole screen.",
      field("private", { placeholder: "Whole screen", "aria-label": "Private mode app", onchange: (e) => { const v = e.target.value; delete L.draft.private; set("private_app", v); } }, S.settings.private_app)),
    h("div", { class: "note small", style: "margin-top:12px" }, "Esc once clears drawings and stops the voice. Esc twice stops everything, in every mode."),
  ],
  Shortcuts: () => [
    shortcut("Hold to talk", "Hold it, say what you want, let go.", "talk_key"),
    shortcut("Start or stop Live", null, "live_key"),
    shortcut("Open DriVon", null, "open_key"),
    S.shortcut_problems.length > 0 && h("p", { class: "warn", role: "status" }, `Another program already uses ${S.shortcut_problems.join(" and ")}. Pick a different one.`),
    S.note && h("p", { class: "warn", role: "status" }, S.note),
  ],
  Privacy: () => [
    h("p", { class: "note" }, S.recipients.length
      ? `While you use it, DriVon sends your screen, your voice and the text of the app you are using to ${S.recipients.join(", ")}. Nothing goes to the makers of DriVon.`
      : "Everything stays on this PC with the model you picked."),
    item("Your agreement", S.settings.consent ? "You agreed to this." : "You have not agreed yet, so nothing is sent.", S.settings.consent && btn("Take it back", () => send("forget_consent")), false),
    flag("Let the model see its own drawings", "Circles and arrows stay in the pictures it gets, so it can build on them.", "drawings_visible"),
    flag("Remember my tasks and preferences", "The last 12 of each go along with your requests. Say “remember that…” to add one.", "memory"),
    (S.memory.tasks.length > 0 || S.memory.preferences.length > 0) && h("div", { class: "card stack small pick" },
      S.memory.preferences.map((x) => h("p", {}, x)), S.memory.tasks.map((x) => h("p", { class: "dim" }, x)),
      h("div", {}, btn("Forget all of it", () => send("clear_memory")))),
  ],
  About: () => [
    h("div", { class: "row", style: "gap:16px" }, h("img", { src: "icon.png", alt: "", style: "width:64px" }),
      h("div", {}, h("h3", { style: "font-size:17px" }, "DriVon"), h("p", { class: "dim" }, `Version ${S.version}`))),
    h("p", { style: "margin:14px 0 6px" }, "An open source agent for Linux that sees your screen, listens while you talk, and acts."),
    h("p", { class: "dim" }, "Built on Freefall, MIT licence."),
    h("div", { class: "row", style: "margin-top:14px" }, btn("DriVon on GitHub", () => send("link", { url: "https://github.com/tawfiqueabrar/DriVon_Linux" })),
      btn("Freefall on GitHub", () => send("link", { url: "https://github.com/walidboulanouar/freefall" })), btn("Open the logs", () => send("logs"))),
    h("div", { style: "margin-top:14px" }, link("Show the first-run guide", () => send("show", { page: "onboarding" }))),
  ],
};

function settings() {
  return h("div", { class: "settings" },
    h("nav", { "aria-label": "Settings" }, Object.keys(PANES).map((n) =>
      h("button", { "aria-current": String(n === L.pane), "data-id": "nav" + n, onclick: () => { L.pane = n; L.drive = false; draw(); } }, n))),
    h("section", { class: "pane", "data-scroll": "pane" + L.pane }, h("h2", {}, L.pane), PANES[L.pane]()));
}

// -------------------------------------------------------------- history

const CLOCKS = [["See", "Taking the picture"], ["Send", "Getting it to the model"], ["Think", "The model deciding"], ["Act", "Doing it on the PC"], ["App", "The app reacting"], ["Check", "Seeing the result"]];
const when = (t) => new Date(t * 1000).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
const STATE = { done: "Done", stopped: "Stopped", failed: "Failed", active: "Working" };

function history() {
  const all = [...(S.task ? [S.task] : []), ...S.history];
  if (!all.length) return h("div", { class: "empty" }, h("h2", {}, "Nothing here yet"), h("p", { class: "dim" }, "Every task shows up here with each step it took."));
  const t = all.find((x) => x.id + x.started === L.open) || all[0];
  const log = () => `${t.title} (${STATE[t.state]}, ${t.mode})\n` + t.steps.map((x) =>
    `${x.ok ? "ok " : "no "} ${x.line}  ${CLOCKS.map(([n], i) => `${n} ${ms(x.clocks[i])}`).join("  ")}${x.error ? "  " + x.error : ""}`).join("\n");
  return h("div", { class: "history" },
    h("div", { class: "list", "data-scroll": "list" }, all.map((x) => h("button", {
      "aria-current": String(x === t), "data-id": x.id + x.started, onclick: () => { L.open = x.id + x.started; draw(); } },
      h("b", {}, x.title), h("span", { class: "small dim" }, `${STATE[x.state]}, ${when(x.started)}`)))),
    h("div", { class: "detail", "data-scroll": "detail" },
      h("div", {}, h("h2", { class: "pick" }, t.title),
        h("p", { class: "dim" }, `${STATE[t.state]} in ${t.live ? "Live, " : ""}${Object.fromEntries(MODES)[t.mode] || t.mode}` + (t.ended ? `, took ${Math.max(0, t.ended - t.started).toFixed(1)} s` : ""))),
      t.answer && h("div", { class: "card pick answer" }, t.answer),
      t.steps.length > 0 && h("table", {},
        h("thead", {}, h("tr", {}, h("th", {}, "Step"), CLOCKS.map(([n, about]) => h("th", { title: about + ", in milliseconds" }, n)))),
        h("tbody", {}, t.steps.map((x) => h("tr", {},
          h("td", { class: "pick" }, h("code", {}, x.line), x.error && h("div", { class: "warn" }, x.error)), x.clocks.map((c) => h("td", {}, ms(c))))))),
      t.steps.length > 0 && h("p", { class: "small dim" }, "Times are in milliseconds."),
      h("div", { class: "row" }, btn("Replay in Dry-run", () => send("replay", { id: t.id }), "", { disabled: t.state === "active" }),
        btn("Copy log", () => navigator.clipboard.writeText(log())), h("span", { class: "grow" }), link("Clear history", () => send("clear_history")))));
}

// ------------------------------------------------------------ first run

// The same order as Freefall's setup: the model and who gets what, the
// permissions, the voice, then an optional try. Skip never passes consent.
const TABS = ["Model", "Permissions", "Voice", "Try it"];

const agreed = () => !!S.settings.consent && S.recipients.every((r) => S.settings.consent.includes(r));

function pickPage(p) {
  return [
    h("p", { class: "dim" }, "It plans every step DriVon takes. You use your own account or key; DriVon has none."),
    L.demo ? [demo(), h("div", { class: "row small" }, h("span", { class: "dim grow" }, "A drawing. Nothing on your PC is seen, touched or sent."), link("Close", () => { L.demo = null; draw(); }))]
      : h("div", {}, link("See how it works first", () => { L.demo = playDemo(); draw(); })),
    h("div", { class: "agents", role: "radiogroup", "aria-label": "Model provider" }, S.providers.filter((x) => x.name !== "Demo").map((x) =>
      h("button", { class: "choice", role: "radio", "aria-checked": String(x.name === p.name), "data-id": "agent" + x.name, onclick: () => set("provider", x.name) },
        h("span", { class: "radio" }), h("span", {}, h("b", {}, x.name), x.name === "Gemini" && h("span", { class: "tag" }, "Free tier"), h("p", { class: "small dim" }, x.hint))))),
    p.key ? keyRow(p) : p.key_url && h("div", {}, btn(p.name === "Local" ? "Get Ollama" : "How to sign in", () => send("link", { url: p.key_url }))),
    S.live_needs_key && !S.needs_key && h("p", { class: "note" }, "This model cannot run Live, where DriVon acts while you talk. Add a Gemini or OpenAI key later in Settings to use it."),
    h("div", { class: "small" }, p.name === "Demo" ? h("span", { class: "good" }, "Demo model picked: it only plans, and needs no key.") : link("Just looking? Use the Demo model", () => set("provider", "Demo"))),
  ];
}

const sharePage = () => [
  h("p", {}, S.recipients.length
    ? `While you use it, DriVon sends your screen, your voice and the text of the app you are using to ${S.recipients.join(" and ")}. It sends nothing before you agree.`
    : "Nothing. The model you picked runs on this PC."),
  h("p", { class: "dim" }, "DriVon has no account and no server of its own. You can take this back in Settings, Privacy."),
  agreed() ? h("p", { class: "good" }, "You agreed.") : h("div", {}, btn("Agree", () => send("consent", { on: true, live: true }), "main")),
];

const permissionsPage = () => [
  h("p", { class: "dim" }, "DriVon needs a microphone to hear you. You decide here how far it may go on your computer."),
  item("Microphone", !S.mic_allowed ? "It is blocked. Turn it on in your sound settings." : S.mics.length ? "Allowed." : "Allowed, but no microphone is connected.",
    S.mic_allowed && S.mics.length ? choose("Microphone", [["", "System default"], ...S.mics.map((v) => [v, v])], S.settings.microphone, (v) => set("microphone", v))
      : btn("Open sound settings", () => send("link", { url: "mic-settings" }), S.mic_allowed ? "" : "main")),
  h("h3", { style: "margin-top:6px" }, "How it acts"),
  [["background", "Background", "Presses buttons and fills fields while you keep using your mouse and keyboard. Many apps on Linux need more than that, and keyboard shortcuts do not work here."],
    ["drive", "Drive", "Best on Linux. Uses your real mouse and keyboard, so it works in every app. Touch the mouse to take over."],
    ["dry-run", "Dry-run", "Only shows what it would do. Good for a first look."]].map(([m, name, about]) =>
    h("button", { class: "choice", role: "radio", "aria-checked": String(S.settings.mode === m), "data-id": "mode" + m, onclick: () => pickMode(m) },
      h("span", { class: "radio" }), h("span", {}, h("b", {}, name), h("p", { class: "small dim" }, about)))),
  driveAsk(),
];

const voicePage = () => [
  h("p", { class: "try" }, "Hold ", h("kbd", {}, S.shortcuts.talk), " to talk, in any app."),
  h("p", { class: "try" }, "Press ", h("kbd", {}, S.shortcuts.live), " for Live: it listens all the time and acts while you talk."),
  S.shortcut_problems.length > 0 && h("p", { class: "warn" }, `Another program already uses ${S.shortcut_problems.join(" and ")}. Change it in Settings, Shortcuts.`),
  h("div", {},
    item("Live model", S.live_needs_key ? "This one still needs its company's key. You can add it later in Settings." : "Listens and acts while you talk.",
      choose("Live model", S.live_models, S.settings.live_provider, (v) => set("live_provider", v))),
    item("Language you speak", "For hold to talk. Live understands any language.", choose("Language", S.languages, S.settings.voice_language, (v) => set("voice_language", v))),
    flag("Also read replies aloud", "Answers are always written on screen too.", "speak_replies")),
];

const tryPage = () => [
  h("p", { class: "try" }, "Hold ", h("kbd", {}, S.shortcuts.talk), " and say: open Text Editor and write hello."),
  h("p", { class: "try" }, "Or start Live, and just keep talking."),
  h("div", { class: "card row" }, h("span", { class: "dot " + S.status }),
    h("span", { class: "grow" }, S.live ? (S.heard || "Live is on. Say something.") : S.listening ? "Listening" : S.label || { ready: "Ready", starting: "Starting" }[S.status] || "Off"),
    btn(S.live ? "Stop Live" : "Start Live", () => send("live", { on: !S.live }))),
  S.needs_key && h("p", { class: "note" }, "DriVon needs a model key before it can work. Go back to Model to add one, or do it later in Settings."),
  S.answer && h("p", { class: "note pick" }, S.answer),
  S.problem && h("p", { class: "note bad pick" }, S.problem),
  flag("Start when I sign in", "DriVon waits in the panel, out of your way.", "autostart"),
  h("p", { class: "small dim" }, "Esc twice stops everything, in every mode."),
];

function onboarding() {
  const p = S.providers.find((x) => x.name === S.settings.provider) || S.providers[0];
  const pages = [
    { tab: 0, title: "Pick your model", ok: !S.needs_key, skip: S.needs_key, body: () => pickPage(p) },
    { tab: 0, title: "What is sent, and to whom", ok: agreed() || S.recipients.length === 0, body: sharePage },
    { tab: 1, title: "Let DriVon hear and act", ok: true, body: permissionsPage },
    { tab: 2, title: "Talk to it", ok: true, body: voicePage },
    { tab: 3, title: "Try it", ok: true, next: "Finish", body: tryPage },
  ];
  const now = pages[L.step];
  const last = L.step === pages.length - 1;
  const go = (n) => {
    L.step = n;
    L.demo = null;
    // The brain starts here, so the last step can be tried for real.
    if (n === pages.length - 1) send("onboarded");
    draw();
  };
  return h("div", { class: "first" },
    h("aside", { class: "rail" },
      h("div", { class: "brand" }, h("img", { src: "icon.png", alt: "" }), "DriVon"),
      h("ol", { "aria-label": "Setup" }, TABS.map((name, i) =>
        h("li", { class: i < now.tab ? "past" : "", "aria-current": i === now.tab && "step" }, h("i", {}, i < now.tab ? icon("check") : String(i + 1)), name)))),
    h("div", { class: "body", "data-scroll": "step" + L.step }, h("h1", {}, now.title), now.body()),
    h("footer", {},
      now.skip && link("Skip for now", () => go(L.step + 1)),
      L.step > 0 && btn("Back", () => go(L.step - 1)),
      btn(now.next || "Continue", () => (last ? send("close") : go(L.step + 1)), "main", { disabled: !now.ok })));
}

// The example: words appear as they are spoken, and the note follows them.
const SAID = "Open a note and write buy milk, bread and two lemons".split(" ");
const demo = () => L.demo.el;
function playDemo() {
  const ns = "http://www.w3.org/2000/svg";
  const arrow = document.createElementNS(ns, "svg");
  arrow.setAttribute("viewBox", "-2 -2 28 28");
  for (const [d, fill, line] of [["M1.5 1.5L9.5 23l3-10.5L23 9.5z", "#fff", 5], ["M1.5 1.5L9.5 23l3-10.5z", "#2f4df5", 1.5], ["M1.5 1.5l11 11L23 9.5z", "#c8f03c", 1.5]]) {
    const e = document.createElementNS(ns, "path");
    for (const [k, v] of Object.entries({ d, fill, stroke: fill, "stroke-width": line, "stroke-linejoin": "round" })) e.setAttribute(k, v);
    arrow.append(e);
  }
  const text = h("div", { class: "page" });
  const win = h("div", { class: "win" }, h("div", { class: "bar" }, "Text Editor"), text);
  const said = h("span");
  const el = h("div", { class: "demo", role: "img", "aria-label": "Example: you say “open a note and write buy milk”, and the note is written while you speak." },
    win, h("div", { class: "said" }, h("b", {}, "You: "), said), arrow);
  const me = { el };
  const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const start = performance.now();
  const ease = (x) => { const k = Math.min(1, Math.max(0, x)); return k * k * (3 - 2 * k); };
  const step = () => {
    const t = still ? 6.5 : ((performance.now() - start) / 1000) % 8;
    // One word every 0.4 s; the window comes at "note", the typing one word behind.
    const n = Math.max(0, Math.floor((t - 0.3) / 0.4) + 1);
    said.textContent = SAID.slice(0, n).join(" ");
    text.textContent = SAID.slice(5, Math.max(5, n - 1 + (n > SAID.length ? 1 : 0))).join(" ");
    const open = ease((t - 1.3) / 0.25);
    win.style.opacity = open;
    win.style.transform = `scale(${0.92 + 0.08 * open})`;
    const w = el.clientWidth || 440;
    const fly = ease((t - 1.5) / 0.5);
    arrow.style.transform = `translate(${w * (0.86 - 0.36 * fly)}px, ${118 - 26 * fly - 34 * Math.sin(Math.PI * fly)}px)`;
    if (!still) requestAnimationFrame(() => L.demo === me && step());
  };
  requestAnimationFrame(step);
  return me;
}

// -------------------------------------------------------------- drawing

const PAGES = { popover, settings, history, onboarding };
let queued = false;
function later() {
  if (queued) return;
  queued = true;
  requestAnimationFrame(() => { queued = false; draw(); });
}

function draw() {
  if (!ready) return;
  const at = document.activeElement;
  // An open list would close under the user's pointer: draw when it is done.
  if (at?.tagName === "SELECT") { dirty = true; return; }
  dirty = false;
  const id = at?.dataset?.id;
  const cursor = at?.tagName === "INPUT" ? [at.selectionStart, at.selectionEnd] : null;
  const scrolls = [...app.querySelectorAll("[data-scroll]")].map((e) => [e.dataset.scroll, e.scrollTop]);
  app.replaceChildren(PAGES[page]());
  for (const [k, top] of scrolls) {
    const e = app.querySelector(`[data-scroll="${CSS.escape(k)}"]`);
    if (e) e.scrollTop = top;
  }
  const steps = app.querySelector('[data-scroll="steps"]');
  if (steps) steps.scrollTop = steps.scrollHeight;
  if (id) {
    const e = app.querySelector(`[data-id="${CSS.escape(id)}"]`);
    e?.focus();
    if (e && cursor) e.setSelectionRange(...cursor);
  }
  if (page === "popover") {
    const tall = Math.ceil(app.firstChild.getBoundingClientRect().height);
    if (tall !== L.tall) { L.tall = tall; send("size", { h: tall }); }
  }
}
document.addEventListener("focusout", (e) => { if (e.target.tagName === "SELECT" && dirty) later(); });
document.addEventListener("keydown", (e) => { if (e.key === "Escape" && page === "popover") send("close"); });
document.addEventListener("contextmenu", (e) => { if (e.target.tagName !== "INPUT") e.preventDefault(); });

window.state = (changed) => {
  Object.assign(S, changed);
  const first = !ready && !!S.settings;
  ready = ready || first;
  later();
  // The window was shown before there was anything to put the cursor in.
  if (first) requestAnimationFrame(() => window.shown());
};
// Back from the sound settings: look at the microphone again.
if (page === "onboarding") window.addEventListener("focus", () => ready && send("look"));
window.shown = () => app.querySelector(".askbar input")?.focus();
send("ready");
