//! One session with the brain: frames, voice and element tables go up,
//! command lines come down and run in order on their own thread.
//!
//! The socket thread never waits for the computer: capture, UI Automation
//! and input each have a thread, so the brain can plan the next step (and
//! Live can keep listening) while the last one still runs.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use freefall_client_core::backend::AxAction;
use freefall_client_core::lines::{Line, parse};
use freefall_client_core::media::{self, MediaKind};
use freefall_client_core::owner::{self, Role};
use freefall_client_core::plan::Mapping;
use freefall_client_core::privacy::{CaptureScope, FrameGuard, ProcessProbe, element_table, plan_capture};
use freefall_client_core::protocol::{
    self, AxElement, DisplayInfo, ErrorEvent, InputNack, LabelUpdated, Mode, NackScope, SessionCreated, TaskUpdated,
    brain::{
        ClockReport, DrawBy, DrawEvent, DrawKind, InkDraw, LiveActivity, LiveState, LiveTranscript, SafetyEvent,
        SafetyOutcome,
    },
    ev,
};
use freefall_client_core::safety::{Decision, InputArbiter, UserEvent};
use freefall_client_core::transport::{Incoming, Transport};
use freefall_lines::commands::{Elements, Parsed, parse_line};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::act::{Actor, Chosen, Outcome};
use crate::clock;
use crate::overlay::board::Item;
use crate::overlay::buddy::{Confirm, State};
use crate::overlay::geom::{Pt, Rect, place, pt, rect};
use crate::overlay::scene::{Hit, Scene};
use crate::platform::{App, Focus, Platform};

/// The overlay, shared with the thread that shows it.
#[derive(Clone)]
pub struct Overlay {
    scene: Arc<Mutex<Scene>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Overlay {
    pub fn new(scene: Scene, wake: impl Fn() + Send + Sync + 'static) -> Overlay {
        Overlay {
            scene: Arc::new(Mutex::new(scene)),
            wake: Arc::new(wake),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, Scene> {
        self.scene.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Change it and show the change.
    pub fn with<R>(&self, f: impl FnOnce(&mut Scene) -> R) -> R {
        let r = f(&mut self.lock());
        (self.wake)();
        r
    }
}

#[derive(Clone)]
pub struct Config {
    pub url: String,
    /// Set when this app started the brain: the brain has to prove it.
    pub token: Option<String>,
    pub mode: Mode,
    pub drive_consent: bool,
    /// Private mode: only this app is seen and used.
    pub bound: Option<App>,
    /// Ask before every risky step. Off: only before paying, deleting or using a
    /// password when the user did not ask for it.
    pub confirmations: bool,
    pub drawings_visible: bool,
    pub speak_live: bool,
    pub memory: String,
}

/// What the app asks of a session.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    Text {
        text: String,
        replay: bool,
    },
    /// 24 kHz mono PCM16 from the microphone.
    Mic(Vec<u8>),
    /// Push to talk ended.
    MicEnd,
    Live {
        provider: String,
    },
    LiveStop,
    Memory(String),
    Task {
        event: &'static str,
        id: Value,
    },
    Insert(String),
    Hit(Hit),
    User(UserEvent),
    SpeakLive(bool),
    /// Stop everything, as Esc twice does.
    Stop,
    Close,
}

/// What a session tells the app.
#[derive(Debug, Clone)]
pub enum Event {
    Connected(SessionCreated),
    /// It ended; the text says why, in plain words.
    Closed(String),
    Label(LabelUpdated),
    Task(TaskUpdated),
    Clock(ClockReport),
    Say(String),
    Error(ErrorEvent),
    Live(LiveState),
    Transcript(LiveTranscript),
    Activity(LiveActivity),
    Voice(Vec<u8>),
    /// The agent's voice must stop now.
    Hush,
    Ran {
        cmd_id: String,
        line: String,
        outcome: Outcome,
    },
    /// Stopped by the user.
    Stopped,
    Log(String),
}

#[derive(Debug, Clone, Deserialize)]
struct Cmd {
    cmd_id: String,
    line: String,
    #[serde(default)]
    frame_seq: Option<u32>,
    #[serde(default)]
    mode: Option<Mode>,
    #[serde(default)]
    element: Option<protocol::ElementRef>,
    #[serde(default)]
    image: Option<Picture>,
}

#[derive(Debug, Clone, Deserialize)]
struct Picture {
    png: String,
}

#[derive(Deserialize)]
struct Cmds {
    cmds: Vec<Cmd>,
    #[serde(default)]
    frame_seq: Option<u32>,
}

struct Shot {
    jpeg: Vec<u8>,
    size: [u32; 2],
    region: [f64; 4],
    display: u32,
    windows: Option<u32>,
    changed: Option<Vec<i64>>,
    spots: Vec<[i64; 4]>,
    at: f64,
}

enum Msg {
    Ask(Ask),
    Displays(Vec<DisplayInfo>),
    Shot(Shot),
    CaptureFailed(String),
    /// The bound app's elements for frame `seq`.
    Table {
        seq: u32,
        frame: [u32; 2],
        items: Vec<AxElement>,
        cut: bool,
    },
    Answer(Value),
    Focus(Option<Focus>, Option<String>),
    Ran {
        ticket: u64,
        cmd: Cmd,
        outcome: Outcome,
    },
    Held(Vec<String>),
    Released(NackAfter, Vec<String>),
}

struct NackAfter {
    scope: NackScope,
    ids: Vec<String>,
    always: bool,
}

enum Job {
    Run {
        ticket: u64,
        cmd: Cmd,
        line: Line,
        map: Option<Mapping>,
    },
    Element {
        ticket: u64,
        cmd: Cmd,
        action: AxAction,
        chosen: Chosen,
    },
    Release(Option<NackAfter>),
}

enum AxJob {
    Table {
        seq: u32,
        map: Mapping,
        app: App,
    },
    Query {
        id: String,
        app: Option<String>,
        /// Only the element under this pixel of the frame.
        at: Option<[i64; 2]>,
        map: Option<Mapping>,
    },
    /// Read ahead for Live: its next click usually asks for these elements.
    Warm {
        map: Mapping,
    },
    Forget,
    Focus {
        after: Option<String>,
    },
}

/// A handle to a running session.
pub struct Session {
    tx: Sender<Msg>,
    closing: Arc<AtomicBool>,
}

impl Session {
    pub fn ask(&self, a: Ask) {
        if a == Ask::Close {
            self.closing.store(true, Ordering::SeqCst);
        }
        let _ = self.tx.send(Msg::Ask(a));
    }

    /// A sender other threads can use (the microphone, the input hooks).
    pub fn sender(&self) -> impl Fn(Ask) + Send + Clone + 'static {
        let tx = self.tx.clone();
        move |a| {
            let _ = tx.send(Msg::Ask(a));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.ask(Ask::Close);
    }
}

pub type Connect = Box<dyn FnOnce() -> Result<Box<dyn Transport + Send>, String> + Send>;

/// Start a session on its own threads. `events` gets everything it says, and
/// `Closed` last.
pub fn start(
    cfg: Config,
    platform: Arc<dyn Platform>,
    overlay: Overlay,
    connect: Connect,
    events: Sender<Event>,
) -> Session {
    let (tx, rx) = channel();
    let closing = Arc::new(AtomicBool::new(false));
    let session = Session {
        tx: tx.clone(),
        closing: closing.clone(),
    };
    let spawned = std::thread::Builder::new().name("session".into()).spawn({
        let events = events.clone();
        move || {
            let why = match connect() {
                Ok(t) => {
                    let mut run = Run::new(cfg, platform, overlay, t, tx, events.clone(), closing);
                    let why = run.serve(&rx);
                    run.end();
                    why
                }
                Err(e) => e,
            };
            let _ = events.send(Event::Closed(why));
        }
    });
    if let Err(e) = spawned {
        let _ = events.send(Event::Closed(format!("cannot start a thread: {e}")));
    }
    session
}

pub const NO_ANSWER: &str = "The brain did not answer in time, so nothing was sent to it.";
pub const NOT_OURS: &str = "Another program is answering on the brain's port and could not prove it is the brain \
                            DriVon started. Nothing was sent to it.";
const NOT_PRIVATE: &str = "Show the shared app's window";
const HEARTBEAT: f64 = 1.0;
/// After the last thing that needs the screen, it is looked at this much longer.
const AWAKE: f64 = 3.0;
/// The longest that words wait for a new picture of the screen.
const FIRST_LOOK: f64 = 1.2;
/// After this long without need of the screen, its capture is taken down too.
const CAPTURE_RESTS: f64 = 30.0;
/// A command older than this is dropped when its target changed meanwhile.
const STALE: f64 = 1.5;
/// How close to the target a change counts, in pixels of the picture. The
/// answer box just above a button changes with every letter.
const NEAR: i64 = 8;
/// A picture that was sent: its number, when it was taken, where it lies, and
/// the places that changed in it (None: not known).
type Seen = (u32, f64, Mapping, Option<Vec<[i64; 4]>>);

struct Run {
    cfg: Config,
    platform: Arc<dyn Platform>,
    overlay: Overlay,
    ws: Box<dyn Transport + Send>,
    events: Sender<Event>,
    closing: Arc<AtomicBool>,
    id: Option<String>,
    n: u64,
    proof: Option<String>,
    verified: bool,
    started: f64,
    capture_go: Arc<AtomicBool>,
    /// The screen is looked at until then. With nothing to do it is not.
    awake_until: f64,
    woke_at: f64,
    /// A picture went up since then.
    looked: bool,
    /// What was asked before that picture.
    unasked: VecDeque<Ask>,
    /// The brain works on a task.
    task_on: bool,
    /// Frames per second the capture thread aims at, times 100.
    pace: Arc<AtomicU64>,
    jobs: Sender<Job>,
    ax: Sender<AxJob>,
    queue: VecDeque<Cmd>,
    running: Option<Cmd>,
    /// Goes up at every stop: what an older command says is ignored.
    ticket: Arc<AtomicU64>,
    seen: HashSet<String>,
    seq: u32,
    frames: VecDeque<Seen>,
    last_sent: f64,
    tables: VecDeque<(String, Vec<AxElement>)>,
    table_n: u64,
    arbiter: InputArbiter,
    planning: bool,
    /// The user took over: old commands may still arrive until the brain says so.
    taken: bool,
    stopped: bool,
    live: Option<LiveState>,
    mic_seq: u32,
    /// When the last sound came in.
    mic_at: f64,
    held: Vec<String>,
    focus: Option<Focus>,
    focus_after: Option<String>,
    last_cmd: Option<String>,
    state_at: f64,
    capture_error: Option<String>,
    confirm: Option<(String, f64)>,
}

fn thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        eprintln!("cannot start the {name} thread: {e}");
    }
}

impl Run {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cfg: Config,
        platform: Arc<dyn Platform>,
        overlay: Overlay,
        ws: Box<dyn Transport + Send>,
        tx: Sender<Msg>,
        events: Sender<Event>,
        closing: Arc<AtomicBool>,
    ) -> Run {
        let (jobs, job_rx) = channel();
        let (ax, ax_rx) = channel();
        let capture_go = Arc::new(AtomicBool::new(false));
        let pace = Arc::new(AtomicU64::new(400));
        let ticket = Arc::new(AtomicU64::new(0));
        thread("capture", {
            let (p, tx, bound, go, pace, closing) = (
                platform.clone(),
                tx.clone(),
                cfg.bound.clone(),
                capture_go.clone(),
                pace.clone(),
                closing.clone(),
            );
            move || capture_loop(&*p, bound, &tx, &go, &pace, &closing)
        });
        thread("actions", {
            let (p, tx, cfg, ticket) = (platform.clone(), tx.clone(), cfg.clone(), ticket.clone());
            move || action_loop(p, &cfg, &tx, &job_rx, &ticket)
        });
        thread("elements", {
            let (p, tx, bound) = (platform.clone(), tx.clone(), cfg.bound.clone());
            move || ax_loop(&*p, bound, &tx, &ax_rx)
        });
        Run {
            cfg,
            platform,
            overlay,
            ws,
            events,
            closing,
            id: None,
            n: 0,
            proof: None,
            verified: false,
            started: clock::now(),
            capture_go,
            awake_until: 0.0,
            woke_at: 0.0,
            looked: true,
            unasked: VecDeque::new(),
            task_on: false,
            pace,
            jobs,
            ax,
            queue: VecDeque::new(),
            running: None,
            ticket,
            seen: HashSet::new(),
            seq: 0,
            frames: VecDeque::new(),
            last_sent: 0.0,
            tables: VecDeque::new(),
            table_n: 0,
            arbiter: InputArbiter::new(),
            planning: false,
            taken: false,
            stopped: false,
            live: None,
            mic_seq: 0,
            mic_at: f64::NEG_INFINITY,
            held: vec![],
            focus: None,
            focus_after: None,
            last_cmd: None,
            state_at: 0.0,
            capture_error: None,
            confirm: None,
        }
    }

    fn say(&self, e: Event) {
        let _ = self.events.send(e);
    }

    fn log(&self, s: impl Into<String>) {
        self.say(Event::Log(s.into()));
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        // Nothing but the greeting goes to a brain that has not proved itself.
        if !self.verified && kind != ev::SESSION_CREATE {
            return Ok(());
        }
        self.n += 1;
        let text = protocol::encode(kind, self.id.as_deref(), clock::now(), self.n, data);
        self.ws.send_text(text)
    }

    fn serve(&mut self, rx: &Receiver<Msg>) -> String {
        match self.pump(rx) {
            Ok(why) | Err(why) => why,
        }
    }

    fn pump(&mut self, rx: &Receiver<Msg>) -> Result<String, String> {
        loop {
            while let Ok(m) = rx.try_recv() {
                self.message(m)?;
            }
            if self.closing.load(Ordering::SeqCst) {
                return Ok("closed".into());
            }
            let awake = self.capture_go.load(Ordering::SeqCst) || !self.verified;
            match self.ws.recv(Duration::from_millis(if awake { 4 } else { 20 }))? {
                Some(Incoming::Text(t)) => self.event(&t)?,
                Some(Incoming::Binary(b)) => {
                    if self.verified
                        && self.cfg.speak_live
                        && !self.stopped
                        && let Ok((MediaKind::VoiceOut, _, _, pcm)) = media::decode(&b)
                    {
                        self.say(Event::Voice(pcm.to_vec()));
                    }
                }
                Some(Incoming::Closed) => {
                    return Ok(self
                        .ws
                        .close_reason()
                        .unwrap_or_else(|| "The brain closed the connection.".into()));
                }
                None => {}
            }
            let now = clock::now();
            if self.id.is_none() && now - self.started > 12.0 {
                return Err(NO_ANSWER.into());
            }
            if self.confirm.as_ref().is_some_and(|(_, end)| now >= *end) {
                self.answer(false)?;
            }
            if self.verified {
                if self.busy(now) {
                    self.wake(now);
                } else if now > self.awake_until {
                    self.capture_go.store(false, Ordering::SeqCst);
                }
                // The screen cannot be seen: the brain says so better than silence.
                if !self.looked && now - self.woke_at > FIRST_LOOK {
                    self.first_look()?;
                }
            }
            if self.capture_go.load(Ordering::SeqCst) && now - self.state_at > 0.5 {
                self.state_at = now;
                let _ = self.ax.send(AxJob::Focus {
                    after: self.last_cmd.clone(),
                });
                self.publish_state()?;
            }
        }
    }

    /// Something is going on that needs to see the screen.
    fn busy(&self, now: f64) -> bool {
        self.live.is_some()
            || self.task_on
            || self.planning
            || self.running.is_some()
            || !self.queue.is_empty()
            || !self.held.is_empty()
            || self.confirm.is_some()
            || now - self.mic_at < 1.0
    }

    /// Look at the screen, now and for a while.
    fn wake(&mut self, now: f64) {
        self.awake_until = now + AWAKE;
        if !self.capture_go.swap(true, Ordering::SeqCst) {
            self.woke_at = now;
            self.looked = false;
            self.state_at = 0.0;
        }
    }

    /// The brain has seen the screen as it is: now it may hear what was asked.
    fn first_look(&mut self) -> Result<(), String> {
        self.looked = true;
        while let Some(a) = self.unasked.pop_front() {
            self.asked(a)?;
        }
        Ok(())
    }

    fn end(&mut self) {
        self.platform.halt();
        self.capture_go.store(false, Ordering::SeqCst);
        self.closing.store(true, Ordering::SeqCst);
        self.ticket.fetch_add(1, Ordering::SeqCst);
        let _ = self.jobs.send(Job::Release(None));
        self.say(Event::Hush);
        self.overlay.with(|s| {
            s.buddy.confirm = None;
            s.buddy.set(State::Idle, None, clock::now());
        });
    }

    fn message(&mut self, m: Msg) -> Result<(), String> {
        match m {
            Msg::Ask(a) => self.asked(a)?,
            Msg::Displays(d) => self.greet(d)?,
            Msg::Shot(s) => self.shot(s)?,
            Msg::CaptureFailed(why) => {
                if self.capture_error.as_deref() != Some(&why) {
                    self.log(format!("capture: {why}"));
                    let short = if why == NOT_PRIVATE {
                        NOT_PRIVATE
                    } else {
                        "Screen capture failed"
                    };
                    self.overlay.with(|s| s.buddy.error(short, clock::now()));
                    self.say(Event::Error(ErrorEvent {
                        code: "capture_start".into(),
                        message: why.clone(),
                        speech_fallback: None,
                    }));
                    self.capture_error = Some(why);
                }
            }
            Msg::Table { seq, frame, items, cut } => self.table(seq, frame, items, cut)?,
            Msg::Answer(v) => self.send(ev::AX_RESULT, &v)?,
            Msg::Focus(f, after) => {
                self.focus = f;
                self.focus_after = after;
            }
            Msg::Held(h) => self.held = h,
            Msg::Released(n, released) => {
                if n.always || !n.ids.is_empty() || !released.is_empty() {
                    if n.scope == NackScope::UserInput {
                        self.taken = true;
                    }
                    self.log(format!("stopped {} commands, let go of {released:?}", n.ids.len()));
                    self.send(
                        ev::INPUT_NACK,
                        &InputNack {
                            scope: n.scope,
                            cmd_ids: n.ids,
                            released,
                        },
                    )?;
                }
            }
            Msg::Ran { ticket, cmd, outcome } => {
                if ticket == self.ticket.load(Ordering::SeqCst) {
                    self.finish(cmd, outcome)?;
                }
            }
        }
        Ok(())
    }

    fn greet(&mut self, displays: Vec<DisplayInfo>) -> Result<(), String> {
        if self.id.is_some() || self.n > 0 {
            return Ok(());
        }
        let mut caps = vec![
            "ax.query",
            "ax.at",
            "ax.elements",
            "live",
            "voice.out",
            "routines",
            "draw",
        ];
        if self.cfg.drawings_visible && self.cfg.bound.is_none() {
            caps.push("draw.visible");
        }
        let mut create = json!({
            "client": "linux/drivon",
            "displays": displays,
            "modes": ["dry-run", "background", "drive", "guide"],
            "mode": self.cfg.mode,
            "input_backend": "linux",
            "capabilities": caps,
            "drive_consent": self.cfg.drive_consent,
            "capture": if self.cfg.bound.is_some() { "app" } else { "screen" },
            "confirmations": if self.cfg.confirmations { json!(true) } else { json!("unasked") },
            "platform": "linux",
        });
        if let Some(a) = &self.cfg.bound {
            create["target_app"] = json!(a.name);
        }
        if let Some(token) = &self.cfg.token {
            let nonce = owner::random_hex()?;
            create["owner_nonce"] = json!(nonce);
            create["owner_proof"] = json!(owner::proof(token, Role::App, &nonce));
            self.proof = Some(owner::proof(token, Role::Brain, &nonce));
        }
        self.send(ev::SESSION_CREATE, &create)
    }

    fn event(&mut self, text: &str) -> Result<(), String> {
        let env: protocol::Envelope =
            serde_json::from_str(text).map_err(|e| format!("The brain sent bad data: {e}"))?;
        let kind = env.kind.as_str();
        if !self.verified && kind != ev::SESSION_CREATED {
            return Ok(());
        }
        fn data<T: serde::de::DeserializeOwned>(v: Value) -> Option<T> {
            serde_json::from_value(v).ok()
        }
        let now = clock::now();
        match kind {
            ev::SESSION_CREATED => {
                if self.id.is_some() {
                    return Ok(());
                }
                let c: SessionCreated = data(env.data).ok_or("The brain's greeting was not understood.")?;
                if let Some(want) = &self.proof
                    && !c.owner_proof.as_deref().is_some_and(|got| owner::matches(got, want))
                {
                    return Err(NOT_OURS.into());
                }
                self.verified = true;
                self.id = Some(c.session.clone());
                self.wake(now);
                if !self.cfg.memory.is_empty() {
                    let m = json!({"text": self.cfg.memory});
                    self.send(ev::MEMORY_SET, &m)?;
                }
                self.say(Event::Connected(c));
            }
            ev::LABEL_UPDATED => {
                if let Some(mut l) = data::<LabelUpdated>(env.data) {
                    self.planning = matches!(l.label.as_str(), "Thinking" | "Working");
                    if matches!(l.label.as_str(), "Paused" | "Listening") {
                        self.taken = false;
                        self.halt(None);
                    }
                    // The brain's word for "nothing to do". Only an open
                    // microphone listens.
                    if l.label == "Listening" && self.live.is_none() && now - self.mic_at > 0.5 {
                        l.label = String::new();
                    }
                    self.overlay
                        .with(|s| s.buddy.set_label(&l.label, l.detail.as_deref(), now));
                    self.say(Event::Label(l));
                }
            }
            ev::COMMANDS => {
                if self.taken || self.stopped {
                    return Ok(());
                }
                if let Some(c) = data::<Cmds>(env.data) {
                    for mut cmd in c.cmds {
                        if !self.seen.insert(cmd.cmd_id.clone()) {
                            continue; // delivered twice: never run twice
                        }
                        cmd.frame_seq = cmd.frame_seq.or(c.frame_seq);
                        self.queue.push_back(cmd);
                    }
                    self.next()?;
                }
            }
            ev::SAFETY_STARTED | ev::SAFETY_FINISHED => {
                if let Some(s) = data::<SafetyEvent>(env.data) {
                    let blocked = s.outcome == Some(SafetyOutcome::Block);
                    if let (ev::SAFETY_STARTED, Some(t), false) = (kind, &s.target, self.stopped) {
                        let map = self.map_for(s.frame_seq);
                        if let Some(p) = map.and_then(|m| m.to_global(t.x as i64, t.y as i64).ok()) {
                            self.fly(pt(p.0, p.1));
                        }
                    }
                    if blocked {
                        let why = s.reason.unwrap_or_else(|| "Blocked for safety".into());
                        self.overlay.with(|o| o.buddy.error(&why, now));
                    }
                }
            }
            ev::CONFIRM_REQUEST => {
                if let Some(r) = data::<protocol::ConfirmRequest>(env.data) {
                    if self.taken || self.stopped {
                        return self.reply(r.confirm_id, false);
                    }
                    let wait = if r.countdown_s.is_finite() && r.countdown_s > 0.0 {
                        r.countdown_s.min(30.0)
                    } else {
                        10.0
                    };
                    self.confirm = Some((r.confirm_id.clone(), now + wait));
                    self.overlay.with(|s| {
                        s.buddy.set(State::Waiting, None, now);
                        s.buddy.confirm = Some(Confirm {
                            id: r.confirm_id,
                            summary: r.summary,
                            total: wait,
                            start: now,
                        });
                    });
                }
            }
            ev::INK_DRAW => {
                if let Some(i) = data::<InkDraw>(env.data) {
                    self.ink(&i);
                }
            }
            ev::SAY => {
                if let Some(s) = data::<protocol::Say>(env.data) {
                    self.overlay.with(|o| o.buddy.say(&s.text, true, now));
                    self.say(Event::Say(s.text));
                }
            }
            ev::TASK_UPDATED => {
                if let Some(t) = data::<TaskUpdated>(env.data) {
                    self.task_on = t.state == "active" && !self.stopped;
                    if t.state == "done" {
                        self.overlay.with(|s| {
                            if s.buddy.state != State::Error {
                                s.buddy.set(State::Done, None, now);
                            }
                        });
                    }
                    self.say(Event::Task(t));
                }
            }
            ev::AX_QUERY => {
                if let Some(q) = data::<protocol::AxQuery>(env.data) {
                    let map = self.frames.back().map(|f| f.2);
                    let _ = self.ax.send(AxJob::Query {
                        id: q.query_id,
                        app: q.app,
                        at: q.at,
                        map,
                    });
                }
            }
            ev::LIVE_STATE => {
                if let Some(l) = data::<LiveState>(env.data) {
                    self.live = l.on.then(|| l.clone());
                    // Live looks as often as its model wants to see.
                    let fps = if l.on { l.fps.unwrap_or(2.0).max(2.0) } else { 4.0 };
                    self.pace.store((fps.min(8.0) * 100.0) as u64, Ordering::SeqCst);
                    self.overlay.with(|s| {
                        s.buddy
                            .set(if l.on { State::Listening } else { State::Idle }, None, now);
                        if let Some(e) = &l.error {
                            s.buddy.error(e, now);
                        }
                    });
                    if !l.on {
                        self.say(Event::Hush);
                    }
                    self.say(Event::Live(l));
                }
            }
            ev::LIVE_TRANSCRIPT => {
                if let Some(t) = data::<LiveTranscript>(env.data) {
                    let says = t.role == protocol::brain::Speaker::Agent;
                    self.overlay.with(|s| s.buddy.say(&t.text, says, now));
                    self.say(Event::Transcript(t));
                }
            }
            ev::LIVE_ACTIVITY => {
                if let Some(a) = data::<LiveActivity>(env.data) {
                    if a.interrupted == Some(true) {
                        self.say(Event::Hush);
                    }
                    if a.who == protocol::brain::Speaker::User && a.active && self.running.is_none() {
                        self.overlay.with(|s| {
                            if s.buddy.confirm.is_none() {
                                s.buddy.set(State::Listening, None, now);
                            }
                        });
                    }
                    self.say(Event::Activity(a));
                }
            }
            ev::CLOCK_REPORT => {
                if let Some(c) = data::<ClockReport>(env.data) {
                    self.say(Event::Clock(c));
                }
            }
            ev::ERROR => {
                if let Some(mut e) = data::<ErrorEvent>(env.data) {
                    // The brain knows itself by its first name.
                    e.message = e.message.replace("Freefall", "DriVon");
                    self.overlay
                        .with(|s| s.buddy.error(&short_error(&e.code, &e.message), now));
                    self.say(Event::Error(e));
                }
            }
            other => self.log(format!("unhandled event {other}")),
        }
        Ok(())
    }

    fn asked(&mut self, a: Ask) -> Result<(), String> {
        if matches!(a, Ask::Text { .. } | Ask::MicEnd | Ask::Live { .. } | Ask::Insert(_)) {
            self.wake(clock::now());
            // The last picture may be hours old: a new one goes first.
            if !self.looked {
                self.unasked.push_back(a);
                return Ok(());
            }
        }
        match a {
            Ask::Text { text, replay } => {
                self.resume();
                let mut d = json!({"text": text});
                if replay {
                    d["replay"] = json!(true);
                }
                self.send(ev::INPUT_TEXT_APPEND, &d)?;
            }
            Ask::Mic(pcm) => {
                self.mic_at = clock::now();
                if self.verified {
                    self.mic_seq = self.mic_seq.wrapping_add(1);
                    self.ws
                        .send_binary(media::encode(MediaKind::AudioIn, clock::now(), self.mic_seq, &pcm))?;
                }
            }
            Ask::MicEnd => {
                self.mic_at = f64::NEG_INFINITY;
                self.resume();
                let (x, y) = self.platform.pointer();
                self.send(ev::INPUT_AUDIO_END, &json!({"pointer": {"x": x, "y": y}}))?;
            }
            Ask::Live { provider } => {
                self.resume();
                let speak = self.cfg.speak_live;
                self.send(ev::LIVE_START, &json!({"provider": provider, "speak": speak}))?;
            }
            Ask::LiveStop => {
                self.unasked.retain(|a| !matches!(a, Ask::Live { .. }));
                self.say(Event::Hush);
                self.send(ev::LIVE_STOP, &json!({}))?;
            }
            Ask::Memory(text) => self.send(ev::MEMORY_SET, &json!({"text": text}))?,
            Ask::Task { event, id } => self.send(event, &json!({"task_id": id}))?,
            Ask::Insert(text) => {
                self.resume();
                self.send(ev::ANSWER_INSERT, &json!({"text": text}))?;
            }
            Ask::Hit(h) => match h {
                Hit::Approve => self.answer(true)?,
                Hit::Deny => self.answer(false)?,
                Hit::Stop => self.stop()?,
                Hit::Close(serial) => {
                    if let Some(i) = self.overlay.with(|s| s.board.dismiss(serial)) {
                        let ids = i.name.map(|n| vec![n]);
                        self.drawn(DrawKind::Dismissed, ids)?;
                    }
                }
                Hit::Copy(_) | Hit::Insert(_) => {}
            },
            Ask::User(e) => {
                let interrupts = matches!(self.cfg.mode, Mode::Drive);
                let busy = interrupts
                    && !self.taken
                    && !self.stopped
                    && (self.planning || self.running.is_some() || !self.queue.is_empty() || !self.held.is_empty());
                match self.arbiter.observe(e, busy) {
                    Decision::Ignore => {}
                    Decision::Interrupt => {
                        let plan = self.planning;
                        self.halt(Some((NackScope::UserInput, plan)));
                    }
                    Decision::KillAll => {
                        self.stop()?;
                        self.arbiter.kill.reset();
                    }
                }
            }
            Ask::SpeakLive(on) => {
                self.cfg.speak_live = on;
                if !on {
                    self.say(Event::Hush);
                }
            }
            Ask::Stop => self.stop()?,
            Ask::Close => {}
        }
        Ok(())
    }

    fn resume(&mut self) {
        self.stopped = false;
        self.taken = false;
        self.arbiter.kill.reset();
    }

    fn stop(&mut self) -> Result<(), String> {
        self.unasked.clear();
        self.task_on = false;
        self.halt(Some((NackScope::Escape, true)));
        self.stopped = true;
        self.clear_ink(true)?;
        self.overlay
            .with(|s| s.buddy.set(State::Paused, Some("Stopped"), clock::now()));
        self.say(Event::Hush);
        self.say(Event::Stopped);
        Ok(())
    }

    /// Drop what is queued, forget what runs and let go of every key.
    fn halt(&mut self, nack: Option<(NackScope, bool)>) {
        self.planning = false;
        if self.confirm.is_some() {
            let _ = self.answer(false);
        }
        let ids: Vec<String> = self
            .running
            .take()
            .into_iter()
            .chain(self.queue.drain(..))
            .map(|c| c.cmd_id)
            .collect();
        self.ticket.fetch_add(1, Ordering::SeqCst);
        if nack.is_some() {
            self.platform.halt();
        }
        if let Some((NackScope::UserInput, _)) = &nack {
            self.taken = true;
        }
        let _ = self.jobs.send(Job::Release(nack.map(|(scope, always)| NackAfter {
            scope,
            ids,
            always,
        })));
    }

    fn answer(&mut self, yes: bool) -> Result<(), String> {
        let Some((id, _)) = self.confirm.take() else {
            return Ok(());
        };
        self.overlay.with(|s| {
            s.buddy.confirm = None;
            s.buddy
                .set(if yes { State::Working } else { State::Idle }, None, clock::now());
        });
        self.reply(id, yes)
    }

    fn reply(&mut self, id: String, yes: bool) -> Result<(), String> {
        self.send(ev::CONFIRM_REPLY, &json!({"confirm_id": id, "approved": yes}))
    }

    // Frames

    fn shot(&mut self, s: Shot) -> Result<(), String> {
        self.capture_error = None;
        let same = s.changed.as_ref().is_some_and(Vec::is_empty);
        if self.looked && same && s.at - self.last_sent < HEARTBEAT {
            return Ok(());
        }
        // Taken before the screen was needed again.
        if !self.looked && s.at < self.woke_at {
            return Ok(());
        }
        self.last_sent = s.at;
        self.seq += 1;
        let map = Mapping {
            region: s.region,
            frame: s.size,
        };
        self.ws
            .send_binary(media::encode(MediaKind::ScreenFrame, s.at, self.seq, &s.jpeg))?;
        let mut meta = json!({
            "seq": self.seq, "width": s.size[0], "height": s.size[1], "display": s.display,
            "scale": f64::from(s.size[0]) / s.region[2].max(1.0), "region": s.region, "captured": s.at,
        });
        if let Some(c) = &s.changed {
            meta["changed_rect"] = json!(c);
        }
        if let Some(w) = s.windows {
            meta["windows"] = json!(w);
        }
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((self.seq, s.at, map, s.changed.map(|_| s.spots)));
        if self.frames.len() > 64 {
            self.frames.pop_front();
        }
        if let Some(app) = &self.cfg.bound {
            let _ = self.ax.send(AxJob::Table {
                seq: self.seq,
                map,
                app: app.clone(),
            });
        } else if self.live.is_some() && !same {
            let _ = self.ax.send(AxJob::Warm { map });
        }
        if !self.looked {
            self.first_look()?;
        }
        Ok(())
    }

    fn map_for(&self, seq: Option<u32>) -> Option<Mapping> {
        seq.and_then(|q| self.frames.iter().find(|f| f.0 == q))
            .or(self.frames.back())
            .map(|f| f.2)
    }

    /// The place the line points at changed since the frame it was written for.
    fn stale(&self, seq: Option<u32>, (x, y): (i64, i64)) -> bool {
        let Some(base) = seq.and_then(|q| self.frames.iter().find(|f| f.0 == q)) else {
            return false;
        };
        clock::now() - base.1 > STALE
            && self.frames.iter().filter(|f| f.0 > base.0).any(|f| match &f.3 {
                None => true,
                Some(spots) => spots.iter().any(|r| {
                    x + NEAR >= r[0] && x - NEAR <= r[0] + r[2] && y + NEAR >= r[1] && y - NEAR <= r[1] + r[3]
                }),
            })
    }

    fn table(&mut self, seq: u32, frame: [u32; 2], items: Vec<AxElement>, cut: bool) -> Result<(), String> {
        if let Some((id, old)) = self.tables.back()
            && *old == items
        {
            let d = json!({"table": id, "frame_seq": seq, "frame": frame, "unchanged": true});
            return self.send(ev::AX_ELEMENTS, &d);
        }
        self.table_n += 1;
        let id = format!("t{}", self.table_n);
        let mut d = json!({"table": id, "frame_seq": seq, "frame": frame, "elements": items});
        if cut {
            d["truncated"] = json!(true);
        }
        self.tables.push_back((id, items));
        if self.tables.len() > 8 {
            self.tables.pop_front();
        }
        self.send(ev::AX_ELEMENTS, &d)
    }

    fn publish_state(&mut self) -> Result<(), String> {
        let front = self.platform.frontmost();
        // In Private mode the other apps' names stay here.
        let front = front.filter(|f| self.cfg.bound.as_ref().is_none_or(|b| b.binding == f.binding));
        let (x, y) = self.platform.pointer();
        let mut s = json!({
            "held": self.held,
            "pointer": {"x": x.round(), "y": y.round()},
            "drive_consent": self.cfg.drive_consent,
        });
        if let Some(f) = front {
            s["frontmost_app"] = json!(f.name);
        }
        if let Some(f) = &self.focus {
            s["ax_focus"] = json!({"role": f.role, "title": f.title});
            if let Some(c) = &f.context {
                s["ax_focus"]["context"] = json!(c);
            }
            if let Some(c) = &self.focus_after {
                s["ax_focus"]["after_cmd"] = json!(c);
            }
            // Where the keys go. In Background they may go to another app than
            // the one the user is in, whose focus this is.
            if self.cfg.mode == Mode::Drive && self.cfg.bound.is_none() {
                s["frontmost_bundle"] = json!(f.program);
            }
        }
        // Every time, changed or not: the brain trusts a focus report only when
        // it came a while after the last command.
        self.send(ev::CLIENT_STATE, &s)
    }

    // Commands

    fn next(&mut self) -> Result<(), String> {
        while self.running.is_none() {
            let Some(cmd) = self.queue.pop_front() else {
                return Ok(());
            };
            self.running = Some(cmd.clone());
            if let Some(out) = self.launch(&cmd) {
                self.finish(cmd, out)?;
            }
        }
        Ok(())
    }

    /// Start a command. Some: it is already over.
    fn launch(&mut self, cmd: &Cmd) -> Option<Outcome> {
        let map = self.map_for(cmd.frame_seq);
        let ticket = self.ticket.load(Ordering::SeqCst);
        if let Some(out) = self.show(cmd, map) {
            return Some(out);
        }
        let line = match parse(&cmd.line) {
            Ok(l) => l,
            Err(e) => return Some(Outcome::fail(format!("bad_command: {e}"))),
        };
        if line.is_element() {
            let action = match &line {
                Line::PressElement { .. } => AxAction::Press,
                Line::FocusElement { .. } => AxAction::Focus,
                Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
                _ => return Some(Outcome::fail("bad_command")),
            };
            let Some(element) = self.element(cmd) else {
                return Some(Outcome::fail("stale_target"));
            };
            let Some(mapping) = self.frames.back().map(|f| f.2) else {
                return Some(Outcome::fail("no_frame_mapping"));
            };
            self.fly(on_screen(&element, &mapping).center());
            let _ = self.jobs.send(Job::Element {
                ticket,
                cmd: cmd.clone(),
                action,
                chosen: Chosen { element, mapping },
            });
            return None;
        }
        if let Line::NoInput { .. } = line {
            return Some(Outcome::done("noop"));
        }
        if let Some(p) = line.point() {
            if self.stale(cmd.frame_seq, p) {
                return Some(Outcome::fail("stale_target"));
            }
            if let Some((x, y)) = map.and_then(|m| m.to_global(p.0, p.1).ok()) {
                self.fly(pt(x, y));
            }
        }
        let _ = self.jobs.send(Job::Run {
            ticket,
            cmd: cmd.clone(),
            line,
            map,
        });
        None
    }

    fn element(&self, cmd: &Cmd) -> Option<AxElement> {
        let r = cmd.element.as_ref()?;
        let (_, items) = self.tables.iter().find(|(id, _)| *id == r.table)?;
        items.iter().find(|e| e.n == Some(r.n)).cloned()
    }

    fn fly(&self, to: Pt) {
        self.overlay.with(|s| {
            let scale = s.display_at(to).1;
            s.buddy.fly(to, scale, clock::now());
        });
    }

    fn finish(&mut self, cmd: Cmd, out: Outcome) -> Result<(), String> {
        if self.running.as_ref().is_none_or(|r| r.cmd_id != cmd.cmd_id) {
            return Ok(()); // stopped meanwhile
        }
        self.running = None;
        self.last_cmd = Some(cmd.cmd_id.clone());
        let _ = self.ax.send(AxJob::Forget);
        let mut r = json!({"cmd_id": cmd.cmd_id, "ok": out.ok, "at": out.at, "observed": out.observed});
        if let Some(e) = &out.error {
            r["error"] = json!(e);
        }
        // The brain checks at once whether the app it opened is in front.
        if first_word(&cmd.line) == "open" {
            self.publish_state()?;
        }
        self.send(ev::COMMAND_RESULTS, &json!({"results": [r]}))?;
        self.say(Event::Ran {
            cmd_id: cmd.cmd_id,
            line: cmd.line,
            outcome: out,
        });
        self.next()
    }

    // Drawings

    fn drawn(&mut self, kind: DrawKind, ids: Option<Vec<String>>) -> Result<(), String> {
        self.send(
            ev::DRAW_EVENT,
            &DrawEvent {
                kind,
                ids,
                by: Some(DrawBy::User),
            },
        )
    }

    fn clear_ink(&mut self, by_user: bool) -> Result<(), String> {
        let cleared = self.overlay.with(|s| s.board.clear());
        if by_user && cleared.is_some() {
            return self.drawn(DrawKind::Cleared, None);
        }
        Ok(())
    }

    /// Lines that show something: `point`, the drawings, `clear`, `copy`.
    fn show(&mut self, cmd: &Cmd, map: Option<Mapping>) -> Option<Outcome> {
        let (w, h) = map.map_or((None, None), |m| {
            (Some(i64::from(m.frame[0])), Some(i64::from(m.frame[1])))
        });
        let element = self.element(cmd);
        let mut els = Elements::default();
        if let (Some(e), Some(n)) = (&element, element.as_ref().and_then(|e| e.n)) {
            els.items.insert(i64::from(n), serde_json::to_value(e).ok()?);
        }
        let c = match parse_line(&cmd.line, w, h, 0, Some(&els), true)? {
            Parsed::Command(c) => c,
            // The other parser says what is wrong with an acting line.
            Parsed::Rejected(r) if freefall_lines::draw::is_any_draw_verb(first_word(&r.raw)) => {
                return Some(Outcome::fail(format!("bad_command: {}", r.reason)));
            }
            Parsed::Rejected(_) => return None,
        };
        let now = clock::now();
        let verb = c.verb.strip_prefix("el_").unwrap_or(&c.verb).to_string();
        let target = element
            .as_ref()
            .zip(self.frames.back())
            .map(|(e, f)| on_screen(e, &f.2));
        let done = || Outcome::done("overlay");
        match verb.as_str() {
            "clear" => {
                let _ = self.clear_ink(false);
                return Some(done());
            }
            "copy" => {
                let Some(p) = &cmd.image else {
                    return Some(Outcome::fail("bad_command: no picture to copy"));
                };
                use base64::Engine;
                let png = base64::engine::general_purpose::STANDARD.decode(&p.png);
                return Some(
                    match png.map_err(|e| e.to_string()).and_then(|b| {
                        if self.cfg.mode == Mode::DryRun {
                            Ok(())
                        } else {
                            self.platform.copy_png(&b)
                        }
                    }) {
                        Ok(()) => Outcome::done("clipboard"),
                        Err(e) => Outcome::fail(format!("copy_failed: {e}")),
                    },
                );
            }
            "point_at" | "point" | "point_el" => {
                let m = map?;
                let at = match target {
                    Some(r) => r.center(),
                    None => {
                        let g = m.to_global(c.int("x"), c.int("y")).ok()?;
                        pt(g.0, g.1)
                    }
                };
                self.fly(at);
                let label = c.args.get("label").and_then(Value::as_str).unwrap_or("");
                self.overlay.with(|s| {
                    if let Some(r) = target {
                        let p = crate::overlay::geom::Placement {
                            rect: r.grow(4.0, 4.0),
                            points: vec![],
                            anchor: r.center(),
                        };
                        let _ = s.board.add(Item::new("box", &Map::new(), p, true, now));
                    }
                    if !label.is_empty() {
                        let scale = s.display_at(at).1;
                        let y = target.map_or(at.y + 34.0 * scale, |r| r.bottom() + 12.0);
                        let p = crate::overlay::geom::Placement {
                            rect: rect(at.x, at.y, 1.0, 1.0),
                            points: vec![],
                            anchor: pt(at.x, y),
                        };
                        let a = Map::from_iter([("text".to_string(), json!(label))]);
                        let _ = s.board.add(Item::new("label", &a, p, true, now));
                    }
                });
                return Some(done());
            }
            v if !freefall_lines::draw::is_draw_verb(v) => return None,
            _ => {}
        }
        if verb == "erase" {
            let name = c.args.get("id").and_then(Value::as_str).map(str::to_string);
            let area = map.and_then(|m| place("erase", &c.args, &m, None, Rect::default()));
            self.overlay.with(|s| match (name, area) {
                (Some(n), _) => s.board.erase_named(&n),
                (None, Some(p)) => s.board.erase_touching(&p.rect),
                _ => {}
            });
            return Some(done());
        }
        let Some(m) = map else {
            return Some(Outcome::fail("no_frame_mapping"));
        };
        let r = self.overlay.with(|s| {
            let bounds = s
                .display_at(target.map_or(pt(m.region[0], m.region[1]), |r| r.center()))
                .0;
            let p = place(&verb, &c.args, &m, target, bounds);
            let anchored = p.is_some();
            let p = match p {
                Some(p) => p,
                None if verb == "answer" => Default::default(),
                None => return Err("no_frame_mapping".to_string()),
            };
            let item = Item::new(&verb, &c.args, p, anchored, now);
            if crate::overlay::board::is_ink(&verb) {
                s.buddy.trace(&item.polyline(), item.draw_time, now);
            }
            s.board.add(item).map(|_| ())
        });
        Some(match r {
            Ok(()) => done(),
            Err(e) => Outcome::fail(e),
        })
    }

    fn ink(&mut self, i: &InkDraw) {
        let Some(m) = self.frames.back().map(|f| f.2) else {
            return;
        };
        let shape = match serde_json::to_value(i.shape)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
        {
            Some(s) if s == "clear" => {
                self.overlay.with(|s| s.board.clear());
                return;
            }
            Some(s) if s == "rect" => "box".to_string(),
            // The brain gives a circle as the box around it.
            Some(s) if s == "circle" && i.params.contains_key("w") => "ellipse".to_string(),
            Some(s) => s,
            None => return,
        };
        let mut a = i.params.clone();
        if let Some(c) = &i.color {
            a.insert("color".into(), json!(c));
        }
        self.overlay.with(|s| {
            let bounds = s.display_at(pt(m.region[0], m.region[1])).0;
            if let Some(p) = place(&shape, &a, &m, None, bounds) {
                let now = clock::now();
                let mut item = Item::new(&shape, &a, p, true, now);
                item.until = now + i.ttl_ms.unwrap_or(1200) as f64 / 1000.0;
                let _ = s.board.add(item);
            }
        });
    }
}

fn first_word(s: &str) -> &str {
    s.split(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .next()
        .unwrap_or("")
}

/// An element's box on the screen.
fn on_screen(e: &AxElement, m: &Mapping) -> Rect {
    let [rx, ry, rw, rh] = m.region;
    let (kx, ky) = (rw / f64::from(m.frame[0].max(1)), rh / f64::from(m.frame[1].max(1)));
    rect(
        rx + e.x as f64 * kx,
        ry + e.y as f64 * ky,
        e.w as f64 * kx,
        e.h as f64 * ky,
    )
}

/// A problem in at most 40 characters, for the companion.
pub fn short_error(code: &str, message: &str) -> String {
    let m = message.trim();
    if !m.is_empty() && m.chars().count() <= 40 {
        return m.into();
    }
    let l = m.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|w| l.contains(w));
    match code {
        "timeout" => "Took too long, so I stopped",
        "stuck" => "Stuck on the same step, so I stopped",
        "max_turns" => "Ran out of steps before finishing",
        "unverified" => "Done, but I could not confirm it",
        "instant" => "That command did not run",
        "insert" => "Insert did not run",
        "agent_acting" => "Another agent is acting",
        "audio" | "audio_busy" | "audio_empty" => "I could not hear that",
        _ if has(&["401", "403", "api key", "unauthorized"]) => "The model refused the key",
        _ if has(&["429", "quota", "rate limit"]) => "The model is busy or out of quota",
        _ if has(&["timed out", "took longer", "timeout"]) => "The model took too long",
        _ if has(&["connect", "network", "offline"]) => "Could not reach the model",
        _ => "That did not work",
    }
    .into()
}

struct Probe<'a>(&'a dyn Platform);

impl ProcessProbe for Probe<'_> {
    fn start_time(&self, pid: u32) -> Option<u64> {
        self.0.start_time(pid)
    }
}

fn capture_loop(
    p: &dyn Platform,
    bound: Option<App>,
    tx: &Sender<Msg>,
    go: &AtomicBool,
    pace: &AtomicU64,
    closing: &AtomicBool,
) {
    p.thread();
    let done = || closing.load(Ordering::SeqCst);
    let begin = || {
        loop {
            match p.capture(bound.as_ref().map(|b| b.binding)) {
                Ok(c) => return Some(c),
                Err(e) => {
                    if done() || tx.send(Msg::CaptureFailed(e)).is_err() {
                        return None;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
    };
    let Some(mut cap) = begin() else { return };
    cap.refresh();
    let displays = cap.displays();
    if tx.send(Msg::Displays(displays)).is_err() {
        return;
    }
    let mut guard = FrameGuard::new(&match &bound {
        Some(b) => CaptureScope::Private {
            display: 1,
            binding: b.binding,
            name: b.name.clone(),
        },
        None => CaptureScope::FullScreen { display: 1 },
    });
    let mut cap = Some(cap);
    let mut used = clock::now();
    while !done() {
        let t0 = clock::now();
        if !go.load(Ordering::SeqCst) {
            // While it is set up, every window draws into a picture of its own
            // and password fields are looked for.
            if t0 - used > CAPTURE_RESTS && p.capture_can_rest() {
                cap = None;
            }
        } else {
            used = t0;
            if cap.is_none() {
                cap = begin();
            }
            let Some(cap) = &mut cap else { return };
            let shot = one_shot(p, &mut **cap, bound.as_ref(), &mut guard, t0);
            let msg = match shot {
                Ok(s) => Msg::Shot(s),
                Err(e) => Msg::CaptureFailed(e),
            };
            if tx.send(msg).is_err() {
                return;
            }
        }
        let every = 100.0 / pace.load(Ordering::SeqCst).max(50) as f64;
        let left = every - (clock::now() - t0);
        std::thread::sleep(Duration::from_secs_f64(if go.load(Ordering::SeqCst) {
            left.max(0.005)
        } else {
            0.02
        }));
    }
}

fn one_shot(
    p: &dyn Platform,
    cap: &mut dyn freefall_client_core::backend::Capture,
    bound: Option<&App>,
    guard: &mut FrameGuard,
    at: f64,
) -> Result<Shot, String> {
    if let Some(why) = guard.tripped() {
        return Err(why.into());
    }
    cap.refresh();
    let windows = if bound.is_some() { cap.windows() } else { vec![] };
    // The screen the user works on: the one with the pointer, or with the shared app.
    let (px, py) = match bound {
        Some(b) => windows
            .iter()
            .filter(|w| w.owner == b.binding && w.on_screen)
            .max_by(|a, b| (a.rect[2] * a.rect[3]).total_cmp(&(b.rect[2] * b.rect[3])))
            .map_or_else(
                || p.pointer(),
                |w| (w.rect[0] + w.rect[2] / 2.0, w.rect[1] + w.rect[3] / 2.0),
            ),
        None => p.pointer(),
    };
    let displays = cap.displays();
    let display = displays
        .iter()
        .find(|d| {
            px >= d.origin[0] && px < d.origin[0] + d.width_pt && py >= d.origin[1] && py < d.origin[1] + d.height_pt
        })
        .or(displays.first())
        .ok_or("no display")?
        .id;
    let bounds = cap.display_bounds(display).ok_or("no display")?;
    let scope = match bound {
        Some(b) => CaptureScope::Private {
            display,
            binding: b.binding,
            name: b.name.clone(),
        },
        None => CaptureScope::FullScreen { display },
    };
    let plan = plan_capture(&scope, bounds, &windows).map_err(|_| NOT_PRIVATE.to_string())?;
    let f = cap.grab(display, &plan)?;
    if !guard.allow(f.owner, &Probe(p)) {
        return Err(guard.tripped().unwrap_or("frame refused").into());
    }
    Ok(Shot {
        jpeg: f.jpeg,
        size: [f.width, f.height],
        region: plan.region,
        display,
        windows: plan.windows,
        changed: f.changed,
        spots: f.spots,
        at,
    })
}

fn action_loop(p: Arc<dyn Platform>, cfg: &Config, tx: &Sender<Msg>, rx: &Receiver<Job>, ticket: &AtomicU64) {
    p.thread();
    let mut actor = Actor::new(p, cfg.mode, cfg.drive_consent, cfg.bound.clone());
    let mut was_held = Vec::new();
    while let Ok(job) = rx.recv() {
        let current = |t: u64| t == ticket.load(Ordering::SeqCst);
        let out = match (job, &mut actor) {
            (Job::Release(n), a) => {
                let released = a.as_mut().map(Actor::release).unwrap_or_default();
                n.map(|n| Msg::Released(n, released))
            }
            (
                Job::Run {
                    ticket: t,
                    cmd,
                    line,
                    map,
                },
                a,
            ) => {
                if let Ok(a) = a.as_mut() {
                    a.settle(&line);
                }
                if !current(t) {
                    continue; // stopped before it began
                }
                let outcome = match (&line, a) {
                    (Line::Wait { ms }, _) => {
                        let end = clock::now() + *ms as f64 / 1000.0;
                        while clock::now() < end && current(t) {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Outcome::done("noop")
                    }
                    (_, Ok(a)) => a.run(&line, map.as_ref(), cmd.mode),
                    (_, Err(e)) => Outcome::fail(e.clone()),
                };
                Some(Msg::Ran {
                    ticket: t,
                    cmd,
                    outcome,
                })
            }
            (
                Job::Element {
                    ticket: t,
                    cmd,
                    action,
                    chosen,
                },
                a,
            ) => {
                if !current(t) {
                    continue;
                }
                let outcome = match a {
                    Ok(a) => a.run_element(&action, &chosen, cmd.mode),
                    Err(e) => Outcome::fail(e.clone()),
                };
                Some(Msg::Ran {
                    ticket: t,
                    cmd,
                    outcome,
                })
            }
        };
        let held = actor.as_ref().map(Actor::held).unwrap_or_default();
        if held != was_held {
            was_held.clone_from(&held);
            let _ = tx.send(Msg::Held(held));
        }
        if let Some(m) = out
            && tx.send(m).is_err()
        {
            break;
        }
    }
    if let Ok(a) = &mut actor {
        a.release();
    }
}

fn ax_loop(p: &dyn Platform, bound: Option<App>, tx: &Sender<Msg>, rx: &Receiver<AxJob>) {
    p.thread();
    let (mut ax, mut points) = match (p.accessibility(true), p.points()) {
        (Ok(a), Ok(b)) => (a, b),
        (a, b) => {
            let why = a.err().or(b.err()).unwrap_or_default();
            eprintln!("elements: {why}");
            // Queries still get an answer, so the brain never waits for one.
            while let Ok(j) = rx.recv() {
                if let AxJob::Query { id, .. } = j {
                    let _ = tx.send(Msg::Answer(json!({"query_id": id, "elements": []})));
                }
            }
            return;
        }
    };
    // When the last look for the keyboard's place ended, how long it took and
    // what had run before it.
    let mut focused: (f64, f64, Option<String>) = (0.0, 0.0, None);
    // The last read, while nothing has run since: (when, app, map, elements).
    let mut warm: Option<(f64, App, Mapping, Vec<AxElement>)> = None;
    let mut read = |app: &App, m: &Mapping| -> Option<(Vec<AxElement>, bool)> {
        let tree = ax.tree(app.binding, m.region, m.frame).ok()?;
        Some(element_table(&tree, app.binding, m.frame))
    };
    let mut pending: VecDeque<AxJob> = VecDeque::new();
    loop {
        if pending.is_empty() {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(j) => pending.push_back(j),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        pending.extend(rx.try_iter());
        // Reads that newer ones replace are skipped; queries come first.
        let q = pending.iter().position(|j| matches!(j, AxJob::Query { .. }));
        let job = match q {
            Some(i) => {
                if pending.iter().take(i).any(|j| matches!(j, AxJob::Forget)) {
                    warm = None;
                }
                pending.remove(i)
            }
            None => pending.pop_front(),
        };
        let Some(job) = job else { continue };
        let later = |f: fn(&AxJob) -> bool| pending.iter().any(f);
        let sent = match job {
            AxJob::Forget => {
                warm = None;
                Ok(())
            }
            AxJob::Table { seq, map, app } => {
                if later(|j| matches!(j, AxJob::Table { .. })) {
                    continue;
                }
                match read(&app, &map) {
                    Some((items, cut)) => tx.send(Msg::Table {
                        seq,
                        frame: map.frame,
                        items,
                        cut,
                    }),
                    None => Ok(()),
                }
            }
            AxJob::Warm { map } => {
                if later(|j| matches!(j, AxJob::Warm { .. } | AxJob::Forget)) {
                    continue;
                }
                if let Some(app) = p.frontmost()
                    && let Some((items, _)) = read(&app, &map)
                {
                    warm = Some((clock::now(), app, map, items));
                }
                Ok(())
            }
            AxJob::Query {
                id,
                at: Some([x, y]),
                map,
                ..
            } => {
                let found = map
                    .and_then(|m| m.to_global(x, y).ok())
                    .and_then(|(x, y)| points.at(x, y));
                let elements: Vec<Value> = found
                    .map(|f| json!({"role": f.role, "title": f.title, "dialog": f.context}))
                    .into_iter()
                    .collect();
                tx.send(Msg::Answer(json!({"query_id": id, "elements": elements})))
            }
            AxJob::Query { id, app, map, .. } => {
                let app = bound
                    .clone()
                    .or_else(|| app.and_then(|n| p.find_app(&n)))
                    .or_else(|| p.frontmost());
                let mut a = json!({"query_id": id, "elements": []});
                if let (Some(app), Some(m)) = (app, map) {
                    let fresh = warm
                        .take()
                        .filter(|(t, w, wm, _)| clock::now() - t < 0.6 && *w == app && *wm == m);
                    let items = match fresh {
                        Some(f) => f.3,
                        None => read(&app, &m).map(|r| r.0).unwrap_or_default(),
                    };
                    let k = [f64::from(m.frame[0]) / m.region[2], f64::from(m.frame[1]) / m.region[3]];
                    let wins: Vec<[i64; 4]> = p
                        .windows_of(app.binding)
                        .iter()
                        .map(|r| {
                            [
                                ((r[0] - m.region[0]) * k[0]).round() as i64,
                                ((r[1] - m.region[1]) * k[1]).round() as i64,
                                (r[2] * k[0]).round() as i64,
                                (r[3] * k[1]).round() as i64,
                            ]
                        })
                        .collect();
                    a = json!({"query_id": id, "app": app.name, "elements": items, "windows": wins, "frame": m.frame});
                }
                tx.send(Msg::Answer(a))
            }
            AxJob::Focus { after } => {
                if later(|j| matches!(j, AxJob::Focus { .. })) {
                    continue;
                }
                // Some apps never say what has the keyboard, and all of the
                // window is read to find it. Not again and again for nothing.
                let t0 = clock::now();
                if after == focused.2 && t0 - focused.0 < (focused.1 * 8.0).min(3.0) {
                    continue;
                }
                let f = points.focus();
                let now = clock::now();
                focused = (now, now - t0, after.clone());
                tx.send(Msg::Focus(f, after))
            }
        };
        if sent.is_err() {
            return;
        }
    }
}
