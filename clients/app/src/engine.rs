//! The app's own logic: what the user pressed, typed or said goes in, and a
//! snapshot for the windows comes out. It runs on one thread and knows
//! nothing of Linux: [`Host`] does that part.

use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use freefall_client_core::protocol::Mode;
use freefall_client_core::protocol::brain::{ClockReport, Speaker};
use freefall_client_core::safety::UserEvent;
use freefall_client_core::transport::WsTransport;
use serde_json::{Value, json};

use crate::brainproc::{self, Brain, Launch};
use crate::clock;
use crate::hotkey::Hotkey;
use crate::overlay::buddy::State;
use crate::overlay::scene::Hit;
use crate::platform::Platform;
use crate::providers::{self, LIVE_MODELS, PROVIDERS, Setup};
use crate::session::{self, Ask, Config, Event, Overlay, Session};
use crate::store::{self, Step, Store, Task};

/// One 40 ms piece of the microphone, or why it stopped.
pub type MicChunk = Result<(Vec<u8>, f32), String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Valid,
    Limited,
    Refused,
    Unreachable,
}

impl Verdict {
    /// The answer to a request that lists the company's models.
    pub fn from_status(status: Option<u32>) -> Verdict {
        match status {
            Some(200..=299) => Verdict::Valid,
            // Gemini answers 400 for a key it does not know.
            Some(400 | 401 | 403) => Verdict::Refused,
            Some(402 | 429) => Verdict::Limited,
            _ => Verdict::Unreachable,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Verdict::Valid => "Key checked and saved on this computer.",
            Verdict::Limited => "Key accepted and saved, but the company says it is over its limit or out of credit.",
            Verdict::Refused => "The company refused this key. Check it and paste it again.",
            Verdict::Unreachable => "Could not check the key (no connection?). Save it anyway, or try again.",
        }
    }
}

/// Where a key is checked: address and headers. None: no such key.
pub fn key_check(name: &str, key: &str) -> Option<(&'static str, Vec<(&'static str, String)>)> {
    let bearer = vec![("Authorization", format!("Bearer {key}"))];
    Some(match name {
        "OPENAI_API_KEY" => ("https://api.openai.com/v1/models", bearer),
        "ANTHROPIC_API_KEY" => (
            "https://api.anthropic.com/v1/models",
            vec![("x-api-key", key.into()), ("anthropic-version", "2023-06-01".into())],
        ),
        "GEMINI_API_KEY" => (
            "https://generativelanguage.googleapis.com/v1beta/models",
            vec![("x-goog-api-key", key.into())],
        ),
        "OPENROUTER_API_KEY" => ("https://openrouter.ai/api/v1/key", bearer),
        "DEEPSEEK_API_KEY" => ("https://api.deepseek.com/models", bearer),
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hot {
    TalkDown,
    TalkUp,
    Open,
    Live,
}

/// What the engine needs from the desktop.
pub trait Host: Send + Sync {
    fn platform(&self) -> Arc<dyn Platform>;
    fn key(&self, name: &str) -> Option<String>;
    fn set_key(&self, name: &str, value: Option<&str>) -> Result<(), String>;
    fn check_key(&self, name: &str, key: &str) -> Verdict;
    fn python(&self) -> Option<PathBuf>;
    /// Open the microphone. Dropping what comes back closes it.
    fn mic(&self, device: &str, to: Box<dyn FnMut(MicChunk) + Send>) -> Result<Box<dyn Any + Send>, String>;
    fn mics(&self) -> Vec<String>;
    /// The desktop lets this app use a microphone.
    fn mic_allowed(&self) -> bool {
        true
    }
    /// The agent's Live voice, 24 kHz mono PCM16.
    fn play(&self, pcm: Vec<u8>);
    /// Read a reply aloud with a voice of this computer.
    fn speak(&self, text: &str, voice: &str, rate: f64);
    fn hush(&self);
    /// Something of the two above still sounds.
    fn sounding(&self) -> bool;
    fn voices(&self) -> Vec<String>;
    /// Register the shortcuts (talk, open, live); the names of the ones
    /// another program has.
    fn shortcuts(&self, keys: [Option<Hotkey>; 3]) -> Vec<String>;
    fn autostart(&self, on: bool) -> Result<(), String>;
    fn copy(&self, text: &str) -> Result<(), String>;
    /// The parts of the snapshot that changed (all of it at first).
    fn publish(&self, changed: &Value);
    /// `popover`, `settings`, `history` or `onboarding`.
    fn show(&self, page: &str);
    fn open_url(&self, url: &str);
    /// Where the user picks the microphone.
    fn sound_settings(&self) {}
    fn quit(&self);
}

pub enum In {
    /// A request from one of the windows: `{"do": "...", ...}`.
    Ui(Value),
    Hot(Hot),
    User(UserEvent),
    Hit(Hit),
    Brain(u64, Result<Brain, String>),
    Session(u64, Event),
    Mic(u64, MicChunk),
    KeyChecked {
        name: String,
        key: String,
        verdict: Verdict,
    },
    /// The keyboard cannot be watched, so Esc cannot stop anything.
    NoStopKey(String),
    Quit,
}

const HELP_URLS: [&str; 2] = [
    "https://github.com/tawfiqueabrar/DriVon_Linux",
    "https://github.com/walidboulanouar/freefall",
];
/// Waits before each new try after the connection dropped.
const RETRY: [f64; 4] = [0.4, 1.5, 4.0, 8.0];
const NO_AUDIO: &str = "No sound from the microphone";

enum Wants {
    Text(String, bool),
    Talk,
    Live,
}

pub struct Engine {
    store: Store,
    host: Arc<dyn Host>,
    overlay: Overlay,
    tx: Sender<In>,
    /// Goes up when the brain or the session is replaced: late news of an
    /// older one is ignored.
    generation: u64,
    launch: Option<Launch>,
    brain: Option<Brain>,
    starting: bool,
    session: Option<Session>,
    connected: bool,
    session_mode: Option<Mode>,
    /// Replaying a task: plan it, never act.
    plan_only: bool,
    /// Asked before there was a session to ask.
    waiting: Vec<Ask>,
    retry: Option<(usize, f64)>,
    mic: Option<Box<dyn Any + Send>>,
    mic_n: u64,
    mic_heard: f64,
    listening: bool,
    live: bool,
    live_on: bool,
    status: Status,
    label: String,
    detail: String,
    answer: Option<String>,
    problem: Option<String>,
    /// What waits for the user to agree who gets the screen and voice.
    consent_for: Option<Wants>,
    heard: String,
    said: String,
    task: Option<Task>,
    specs: Vec<String>,
    key_note: Option<(String, String, bool)>,
    /// A key that could not be checked, kept until the user decides.
    unchecked: Option<(String, String)>,
    note: Option<String>,
    key_problems: Vec<String>,
    python: Option<PathBuf>,
    env: Vec<(String, String)>,
    last: Value,
    quit: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Status {
    Off,
    Starting,
    Ready,
    Failed(String),
}

impl Engine {
    /// `env`: more variables for the brain (tests point it at a local model).
    pub fn start(store: Store, host: Arc<dyn Host>, overlay: Overlay, env: Vec<(String, String)>) -> Sender<In> {
        let (tx, rx) = channel();
        let python = host.python();
        let mut engine = Engine {
            store,
            host,
            overlay,
            tx: tx.clone(),
            generation: 0,
            launch: None,
            brain: None,
            starting: false,
            session: None,
            connected: false,
            session_mode: None,
            plan_only: false,
            waiting: vec![],
            retry: None,
            mic: None,
            mic_n: 0,
            mic_heard: 0.0,
            listening: false,
            live: false,
            live_on: false,
            status: Status::Off,
            label: String::new(),
            detail: String::new(),
            answer: None,
            problem: None,
            consent_for: None,
            heard: String::new(),
            said: String::new(),
            task: None,
            specs: vec![],
            key_note: None,
            unchecked: None,
            note: None,
            key_problems: vec![],
            python,
            env,
            last: Value::Null,
            quit: false,
        };
        let spawned = std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || engine.run(&rx));
        if let Err(e) = spawned {
            eprintln!("cannot start the engine thread: {e}");
        }
        tx
    }

    fn run(&mut self, rx: &Receiver<In>) {
        self.look();
        self.register();
        if self.store.settings.onboarded {
            self.brain_up();
        } else {
            self.host.show("onboarding");
        }
        self.publish();
        while !self.quit {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(m) => {
                    self.handle(m);
                    while let Ok(m) = rx.try_recv() {
                        self.handle(m);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
            self.publish();
        }
        self.mic = None;
        self.session = None;
        let _ = self.store.save_history();
        // The brain ends its session, then its process.
        self.brain = None;
        self.host.quit();
    }

    // ----------------------------------------------------------- settings

    fn mode(&self) -> Mode {
        let s = &self.store.settings;
        // The scripted demo model may never act, and a replay only plans.
        if self.plan_only || s.provider == "Demo" {
            return Mode::DryRun;
        }
        match Mode::parse(&s.mode) {
            Some(Mode::Drive) if s.drive_consent => Mode::Drive,
            Some(Mode::DryRun) => Mode::DryRun,
            _ => Mode::Background,
        }
    }

    /// Put the settings that show on the overlay there.
    fn look(&self) {
        let s = &self.store.settings;
        self.overlay.with(|o| {
            o.buddy.visible = s.show_companion;
            o.buddy.follow = s.follow_pointer;
            o.share_ink = s.drawings_visible;
        });
    }

    fn register(&mut self) {
        let s = &self.store.settings;
        let keys = [&s.talk_key, &s.open_key, &s.live_key].map(|k| Hotkey::parse(k));
        self.key_problems = self.host.shortcuts(keys);
    }

    fn save(&mut self) {
        if let Err(e) = self.store.save_settings() {
            self.note = Some(e);
        }
    }

    fn launch_now(&self) -> Option<Launch> {
        let s = &self.store.settings;
        let keys: Vec<(String, String)> = providers::brain_keys(&s.provider, &s.live_provider)
            .into_iter()
            .filter_map(|k| Some((k.to_string(), self.host.key(k)?)))
            .collect();
        let has = |n: &str| keys.iter().any(|k| k.0 == n);
        let mut args: Vec<String> = vec![];
        // Speech to text needs OpenAI's key unless told otherwise; Google's
        // free key works too, and Google is already named then.
        if !has("OPENAI_API_KEY") && has("GEMINI_API_KEY") {
            args.extend(["--stt".into(), "gemini:gemini-3.5-flash-lite".into()]);
        }
        if !s.voice_language.is_empty() {
            args.extend(["--stt-language".into(), s.voice_language.clone()]);
        }
        Some(Launch {
            python: self.python.clone()?,
            spec: providers::spec(&s.provider, &s.model),
            args,
            keys,
            logs: self.store.dir().join("logs"),
            data: self.store.dir().join("brain"),
            env: self.env.clone(),
        })
    }

    fn recipients(&self, live: bool) -> Vec<String> {
        let s = &self.store.settings;
        providers::recipients(&Setup {
            provider: &s.provider,
            model: &s.model,
            live: live.then_some(s.live_provider.as_str()),
            openai_key: self.host.key("OPENAI_API_KEY").is_some(),
            reported: &self.specs,
        })
    }

    /// Whether the user agreed to every company that would get something.
    fn agreed(&self, live: bool) -> bool {
        let Some(ok) = &self.store.settings.consent else {
            return false;
        };
        self.recipients(live).iter().all(|r| ok.contains(r))
    }

    // -------------------------------------------------- brain and session

    /// Start the brain, or start it again when what it runs with changed.
    fn brain_up(&mut self) {
        let Some(l) = self.launch_now() else {
            self.status = Status::Failed("DriVon's built-in brain is missing. Install DriVon again.".into());
            return;
        };
        let same = self.launch.as_ref() == Some(&l);
        if same && (self.brain.is_some() || self.starting) {
            return;
        }
        self.drop_session();
        self.generation += 1;
        self.status = Status::Starting;
        self.starting = true;
        self.specs.clear();
        self.launch = Some(l.clone());
        let old = self.brain.take();
        let (tx, n) = (self.tx.clone(), self.generation);
        std::thread::spawn(move || {
            drop(old); // its port is free before the next one looks for it
            let r = Brain::start(&l, ([127, 0, 0, 1], brainproc::PORT).into(), brainproc::START_WAIT);
            let _ = tx.send(In::Brain(n, r));
        });
    }

    fn drop_session(&mut self) {
        self.session = None;
        self.connected = false;
        self.live_on = false;
        self.session_mode = None;
        self.end_task("stopped");
        self.overlay.with(|s| {
            s.buddy.confirm = None;
        });
    }

    /// A session in the mode the user chose. Only after they agreed.
    fn connect(&mut self) {
        self.brain_up();
        let mode = self.mode();
        if self.session.is_some() && self.session_mode == Some(mode) {
            return;
        }
        let Some((url, token)) = self.brain.as_ref().map(|b| (b.url.clone(), b.token.clone())) else {
            return; // it starts when the brain is there
        };
        self.drop_session();
        self.generation += 1;
        let s = &self.store.settings;
        let bound = if s.private_app.is_empty() {
            None
        } else {
            match self.host.platform().find_app(&s.private_app) {
                Some(a) => Some(a),
                None => {
                    // Never the whole screen instead of the one app.
                    let why = format!(
                        "{} is not open. Open it, or turn private mode off in Settings.",
                        s.private_app
                    );
                    self.waiting.clear();
                    self.fail("Open the shared app first", &why);
                    return;
                }
            }
        };
        let cfg = Config {
            url: url.clone(),
            token: Some(token),
            mode,
            drive_consent: s.drive_consent,
            bound,
            confirmations: s.ask_first,
            drawings_visible: s.drawings_visible,
            speak_live: s.live_voice,
            memory: if s.memory {
                self.store.memory.context()
            } else {
                String::new()
            },
        };
        let (events, rx) = channel();
        let (tx, n) = (self.tx.clone(), self.generation);
        std::thread::spawn(move || {
            for e in rx {
                if tx.send(In::Session(n, e)).is_err() {
                    return;
                }
            }
        });
        self.session = Some(session::start(
            cfg,
            self.host.platform(),
            self.overlay.clone(),
            Box::new(move || WsTransport::connect(&url, Duration::from_secs(5)).map(|t| Box::new(t) as _)),
            events,
        ));
        self.session_mode = Some(mode);
    }

    /// Ask now, or as soon as there is a session.
    fn ask(&mut self, a: Ask) {
        self.connect();
        match &self.session {
            Some(s) if self.connected => s.ask(a),
            _ => self.waiting.push(a),
        }
    }

    fn agree_first(&mut self, live: bool, w: Wants) -> Option<Wants> {
        if self.agreed(live) {
            return Some(w);
        }
        self.consent_for = Some(w);
        self.host.show("popover");
        None
    }

    fn fail(&mut self, short: &str, full: &str) {
        self.problem = Some(full.into());
        let now = clock::now();
        self.overlay.with(|s| {
            s.buddy.error(short, now);
            s.buddy.say(full, false, now);
        });
    }

    /// The key the chosen model needs, when it is not saved.
    fn missing_key(&self, live: bool) -> Option<(&'static str, &'static str)> {
        let s = &self.store.settings;
        let key = if live {
            Some(providers::live_key(&s.live_provider))
        } else {
            providers::provider(&s.provider).key
        }?;
        let who = PROVIDERS
            .iter()
            .find(|p| p.key == Some(key))
            .map_or("this model", |p| p.name);
        self.host.key(key).is_none().then_some((key, who))
    }

    // ------------------------------------------------------- what is asked

    fn ask_text(&mut self, text: &str, replay: bool) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some((_, who)) = self.missing_key(false) {
            self.fail(
                "Add a key first",
                &format!("{who} needs a key. Paste it in Settings, Models, or pick another model."),
            );
            return;
        }
        let Some(_) = self.agree_first(false, Wants::Text(text.clone(), replay)) else {
            return;
        };
        self.answer = None;
        self.problem = None;
        self.host.hush();
        if replay {
            self.waiting.clear();
        }
        self.plan_only = replay;
        self.ask(Ask::Text { text, replay });
    }

    fn open_mic(&mut self) -> bool {
        self.mic_n += 1;
        let (tx, n) = (self.tx.clone(), self.mic_n);
        self.mic_heard = clock::now();
        let to = Box::new(move |c| {
            let _ = tx.send(In::Mic(n, c));
        });
        match self.host.mic(&self.store.settings.microphone, to) {
            Ok(m) => {
                self.mic = Some(m);
                true
            }
            Err(e) => {
                self.fail("Microphone unavailable", &e);
                false
            }
        }
    }

    fn talk(&mut self) {
        self.host.hush();
        if self.listening || self.live {
            return;
        }
        if let Some((_, who)) = self.missing_key(false) {
            self.fail(
                "Add a key first",
                &format!("{who} needs a key. Paste it in Settings, Models."),
            );
            return;
        }
        if self.agree_first(false, Wants::Talk).is_none() {
            return;
        }
        self.waiting.clear();
        self.plan_only = false;
        self.connect();
        if self.open_mic() {
            self.listening = true;
            self.answer = None;
            self.problem = None;
            self.overlay.with(|s| s.buddy.set(State::Listening, None, clock::now()));
        }
    }

    fn talk_end(&mut self) {
        if !self.listening {
            return;
        }
        self.mic = None;
        self.listening = false;
        self.ask(Ask::MicEnd);
        self.overlay.with(|s| {
            s.buddy.level = 0.0;
            s.buddy.set(State::Thinking, None, clock::now());
        });
    }

    fn set_live(&mut self, on: bool) {
        if on == self.live {
            return;
        }
        if !on {
            self.live_end();
            return;
        }
        if let Some((_, who)) = self.missing_key(true) {
            self.fail(
                "Live needs a key",
                &format!("Live needs a {who} key, so it can listen while you talk. Paste it in Settings, Models."),
            );
            return;
        }
        if self.agree_first(true, Wants::Live).is_none() {
            return;
        }
        if self.listening {
            self.mic = None;
            self.listening = false;
        }
        self.waiting.clear();
        self.plan_only = false;
        self.problem = None;
        self.live = true;
        self.live_on = false;
        self.heard.clear();
        self.said.clear();
        // The first words count, so the microphone opens at once; they wait
        // until the model is there.
        if !self.open_mic() {
            self.live = false;
            return;
        }
        let provider = self.store.settings.live_provider.clone();
        self.ask(Ask::Live { provider });
        self.overlay
            .with(|s| s.buddy.set(State::Listening, Some("Starting Live"), clock::now()));
    }

    fn live_end(&mut self) {
        if !self.live {
            return;
        }
        self.live = false;
        self.live_on = false;
        self.mic = None;
        self.waiting.clear();
        self.host.hush();
        if let Some(s) = &self.session {
            s.ask(Ask::LiveStop);
        }
        self.end_task("done");
        self.overlay.with(|s| {
            s.buddy.level = 0.0;
            s.buddy.set(State::Idle, None, clock::now());
        });
    }

    fn stop(&mut self) {
        self.host.hush();
        self.live_end();
        self.mic = None;
        self.listening = false;
        self.waiting.clear();
        if let Some(s) = &self.session {
            s.ask(Ask::Stop);
        }
        self.end_task("stopped");
    }

    // ------------------------------------------------------------- history

    fn begin_task(&mut self, id: String, title: String) {
        let same = self.task.as_ref().is_some_and(|t| t.id == id);
        if same {
            return;
        }
        self.end_task("done");
        self.task = Some(Task {
            id,
            title,
            mode: self.session_mode.unwrap_or_default().as_str().into(),
            state: "active".into(),
            live: self.live,
            started: store::epoch(),
            ..Task::default()
        });
    }

    fn end_task(&mut self, state: &str) {
        let Some(mut t) = self.task.take() else { return };
        // Talking without asking for anything is not a task.
        if t.live && t.steps.is_empty() {
            return;
        }
        t.state = state.into();
        t.ended = Some(store::epoch());
        t.answer = t.answer.or_else(|| self.answer.clone());
        self.store.history.insert(0, t);
        if let Err(e) = self.store.save_history() {
            self.note = Some(e);
        }
    }

    fn clocks(&mut self, c: &ClockReport) {
        let set = |steps: &mut Vec<Step>| {
            let Some(s) = steps.iter_mut().find(|s| s.id == c.cmd_id) else {
                return false;
            };
            s.clocks = [c.obs, c.net, c.inf, c.disp, c.app, c.fb];
            true
        };
        // The last step's report can come after its task ended.
        if !self.task.as_mut().is_some_and(|t| set(&mut t.steps))
            && let Some(t) = self.store.history.first_mut()
        {
            set(&mut t.steps);
        }
    }

    // -------------------------------------------------------------- events

    fn handle(&mut self, m: In) {
        match m {
            In::Ui(v) => self.ui(&v),
            In::Hot(h) => match h {
                Hot::TalkDown => self.talk(),
                Hot::TalkUp => self.talk_end(),
                Hot::Open => self.host.show("popover"),
                Hot::Live => self.set_live(!self.live),
            },
            In::User(e) => {
                if let Some(s) = &self.session {
                    s.ask(Ask::User(e));
                }
            }
            In::Hit(h) => self.hit(h),
            In::Brain(n, r) => self.brain_answer(n, r),
            In::Session(n, e) if n == self.generation => self.session_event(e),
            In::Session(..) => {}
            In::Mic(n, c) => self.mic_chunk(n, c),
            In::KeyChecked { name, key, verdict } => self.key_checked(name, key, verdict),
            In::NoStopKey(e) => {
                self.note = Some(format!(
                    "DriVon cannot watch for Esc here ({e}). Use the Stop button to stop it."
                ));
            }
            In::Quit => self.quit = true,
        }
    }

    fn brain_answer(&mut self, n: u64, r: Result<Brain, String>) {
        if n < self.generation && self.starting {
            // Another one is on its way; this one ends here.
            std::thread::spawn(move || drop(r));
            return;
        }
        self.starting = false;
        match r {
            Ok(b) => {
                self.brain = Some(b);
                self.status = Status::Ready;
                // Connected before the first word, so the first word is quick.
                if self.agreed(false) || !self.waiting.is_empty() || self.listening || self.live {
                    self.connect();
                }
            }
            Err(e) => {
                self.waiting.clear();
                self.mic = None;
                (self.listening, self.live) = (false, false);
                self.status = Status::Failed(e.clone());
                self.fail("The brain did not start", &e);
            }
        }
    }

    fn mic_chunk(&mut self, n: u64, c: MicChunk) {
        if n != self.mic_n || self.mic.is_none() {
            return;
        }
        match c {
            Ok((mut pcm, level)) => {
                self.mic_heard = clock::now();
                self.overlay.with(|s| s.buddy.level = f64::from(level));
                // The speakers play the agent's voice into the microphone:
                // it must not hear itself and answer itself.
                if self.live && self.host.sounding() {
                    pcm.fill(0);
                }
                match &self.session {
                    Some(s) if self.connected && (self.listening || self.live_on) => s.ask(Ask::Mic(pcm)),
                    // At most ten seconds of what was said before it was ready.
                    _ if self.waiting.len() < 250 => self.waiting.push(Ask::Mic(pcm)),
                    _ => {}
                }
            }
            Err(e) => {
                self.stop();
                self.fail("Microphone unavailable", &e);
            }
        }
    }

    fn session_event(&mut self, e: Event) {
        match e {
            Event::Connected(c) => {
                self.connected = true;
                self.retry = None;
                self.status = Status::Ready;
                self.specs = [c.provider, c.decider, c.stt].into_iter().flatten().collect();
                // The brain may use a company the user was never told about.
                if !self.agreed(self.live) {
                    self.drop_session();
                    self.waiting.clear();
                    self.consent_for = Some(if self.live { Wants::Live } else { Wants::Talk });
                    self.mic = None;
                    (self.listening, self.live) = (false, false);
                    self.host.show("popover");
                    return;
                }
                let (mic, asks): (Vec<Ask>, Vec<Ask>) = std::mem::take(&mut self.waiting)
                    .into_iter()
                    .partition(|a| self.live && matches!(a, Ask::Mic(_)));
                if let Some(s) = &self.session {
                    for a in asks {
                        s.ask(a);
                    }
                }
                self.waiting = mic; // they go once the Live model is there
            }
            Event::Closed(why) => {
                let was = self.connected;
                self.drop_session();
                self.overlay.with(|s| s.buddy.set(State::Idle, None, clock::now()));
                if let Some(e) = self.brain.as_mut().and_then(Brain::exited) {
                    self.brain = None;
                    self.launch = None;
                    self.status = Status::Failed(e);
                }
                if why == "closed" {
                    return;
                }
                let n = self.retry.map_or(0, |r| r.0);
                if n >= RETRY.len() {
                    self.retry = None;
                    self.mic = None;
                    (self.listening, self.live) = (false, false);
                    self.waiting.clear();
                    self.fail(
                        "Connection lost",
                        &format!("The connection to the brain was lost ({why})."),
                    );
                    return;
                }
                if was && self.live {
                    let provider = self.store.settings.live_provider.clone();
                    self.waiting.insert(0, Ask::Live { provider });
                }
                self.retry = Some((n + 1, clock::now() + RETRY[n]));
            }
            Event::Label(l) => {
                self.label = l.label;
                self.detail = l.detail.unwrap_or_default();
            }
            Event::Task(t) => {
                let id = t.task_id.to_string();
                match t.state.as_str() {
                    "active" => {
                        if self.store.settings.memory && self.session_mode != Some(Mode::DryRun) {
                            self.store.memory.record(&t.title);
                            let _ = self.store.save_memory();
                            if let Some(s) = &self.session {
                                s.ask(Ask::Memory(self.store.memory.context()));
                            }
                        }
                        self.begin_task(id, t.title);
                    }
                    state => {
                        if self.task.as_ref().is_some_and(|x| x.id == id) {
                            let state = if state == "done" { "done" } else { "stopped" };
                            self.end_task(state);
                        }
                    }
                }
            }
            Event::Clock(c) => self.clocks(&c),
            Event::Say(t) => {
                if self.store.settings.speak_replies && !self.live {
                    let s = &self.store.settings;
                    self.host.speak(&t, &s.voice, s.voice_rate);
                }
                self.answer = Some(t);
            }
            Event::Error(e) => {
                self.problem = Some(e.message.clone());
                if self.task.is_some() && !self.live {
                    self.answer = None;
                    self.end_task("failed");
                }
            }
            Event::Live(l) => {
                self.live_on = l.on && self.live;
                if l.on && !self.live {
                    if let Some(s) = &self.session {
                        s.ask(Ask::LiveStop); // turned off while it was starting
                    }
                } else if l.on {
                    for a in std::mem::take(&mut self.waiting) {
                        if let Some(s) = &self.session {
                            s.ask(a);
                        }
                    }
                } else if self.live {
                    self.live = false;
                    self.mic = None;
                    self.end_task("done");
                    self.overlay.with(|s| s.buddy.level = 0.0);
                    if let Some(e) = l.error {
                        let (short, full) = live_problem(&e);
                        self.fail(short, &full);
                    }
                }
            }
            Event::Transcript(t) => {
                let to = if t.role == Speaker::User {
                    &mut self.heard
                } else {
                    &mut self.said
                };
                *to = t
                    .text
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
            }
            Event::Voice(pcm) => self.host.play(pcm),
            Event::Hush => self.host.hush(),
            Event::Ran { cmd_id, line, outcome } => {
                // Live's last step can come after Live ended: nothing else ends it.
                let late = self.task.is_none() && !self.live;
                if self.task.is_none() {
                    let title = if self.live && !self.heard.is_empty() {
                        self.heard.clone()
                    } else {
                        line.clone()
                    };
                    self.begin_task(cmd_id.clone(), title);
                }
                let refused = outcome.error.as_deref().is_some_and(|e| e.contains("need drive mode"));
                if let Some(t) = &mut self.task {
                    let via = outcome.observed.get("via").and_then(Value::as_str).unwrap_or_default();
                    t.steps.push(Step {
                        id: cmd_id,
                        line,
                        ok: outcome.ok,
                        error: outcome.error,
                        via: via.into(),
                        clocks: [None; 6],
                    });
                    if t.steps.len() > 400 {
                        t.steps.remove(0);
                    }
                }
                if late {
                    self.end_task("done");
                }
                if refused {
                    self.note = Some(
                        "That needs the mouse or the keyboard, and Linux only allows those in Drive mode. \
                         Switch to Drive if you want DriVon to use your mouse and keyboard."
                            .into(),
                    );
                }
            }
            Event::Stopped => {
                self.live = false;
                self.live_on = false;
                self.listening = false;
                self.mic = None;
                self.waiting.clear();
                self.end_task("stopped");
            }
            Event::Activity(_) => {}
            Event::Log(l) => eprintln!("session: {l}"),
        }
    }

    fn hit(&mut self, h: Hit) {
        let text = |serial: u64| {
            self.overlay
                .lock()
                .board
                .items
                .iter()
                .find(|i| i.serial == serial)
                .and_then(|i| i.text.clone())
        };
        match h {
            Hit::Copy(n) => {
                if let Some(t) = text(n)
                    && self.host.copy(&t).is_ok()
                {
                    self.overlay.with(|s| {
                        s.copied = Some((n, clock::now()));
                        s.dirty = true;
                    });
                }
            }
            Hit::Insert(n) => {
                if let Some(t) = text(n) {
                    self.ask(Ask::Insert(t));
                }
            }
            Hit::Stop => self.stop(),
            h => {
                if let Some(s) = &self.session {
                    s.ask(Ask::Hit(h));
                }
            }
        }
    }

    fn tick(&mut self) {
        if let Some((n, at)) = self.retry
            && clock::now() >= at
        {
            self.retry = Some((n, f64::INFINITY));
            self.connect();
        }
        if self.mic.is_some() {
            let quiet = clock::now() - self.mic_heard;
            if quiet > 12.0 {
                let live = self.live;
                self.stop();
                self.fail(
                    if live { "Live is off: no sound" } else { NO_AUDIO },
                    "The microphone gave no sound, so DriVon stopped listening. Check it in your \
                     sound settings, or pick another one in Settings, Voice.",
                );
            } else if quiet > 2.0 {
                self.overlay.with(|s| {
                    if s.buddy.confirm.is_none() && s.buddy.label != NO_AUDIO {
                        s.buddy.error(NO_AUDIO, clock::now());
                    }
                });
            }
        }
    }

    // ------------------------------------------------------- the windows ask

    fn ui(&mut self, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
        let on = v.get("on").and_then(Value::as_bool).unwrap_or_default();
        match s("do") {
            "ask" => self.ask_text(s("text"), false),
            "talk" => {
                if self.listening {
                    self.talk_end();
                } else {
                    self.talk();
                }
            }
            "live" => self.set_live(on),
            "toggle_live" => self.set_live(!self.live),
            "stop" => self.stop(),
            "approve" => self.hit(Hit::Approve),
            "deny" => self.hit(Hit::Deny),
            "consent" => self.consent(on, v.get("live").and_then(Value::as_bool) == Some(true)),
            "forget_consent" => {
                self.stop();
                self.drop_session();
                self.store.settings.consent = None;
                self.save();
            }
            "mode" => self.set_mode(s("mode"), v.get("agree").and_then(Value::as_bool) == Some(true)),
            "set" => self.set(s("key"), v.get("value").unwrap_or(&Value::Null)),
            "save_key" => self.save_key(s("name"), s("value")),
            "save_unchecked" => {
                if let Some((n, k)) = self.unchecked.take() {
                    self.key_saved(&n, &k, "Key saved, not checked.");
                }
            }
            "delete_key" => {
                if providers::key_names().contains(&s("name")) {
                    let r = self.host.set_key(s("name"), None);
                    let note = r.err().unwrap_or_else(|| "Key deleted.".into());
                    self.key_note = Some((s("name").into(), note, true));
                    self.after_change();
                }
            }
            "copy" => {
                if let Some(a) = &self.answer {
                    let _ = self.host.copy(a);
                }
            }
            "insert" => {
                if let Some(a) = self.answer.clone() {
                    self.ask(Ask::Insert(a));
                }
            }
            "dismiss" => {
                self.answer = None;
                self.problem = None;
                self.note = None;
            }
            "replay" => {
                if let Some(t) = self.store.history.iter().find(|t| t.id == s("id")) {
                    let title = t.title.clone();
                    self.ask_text(&title, true);
                }
            }
            "clear_history" => {
                self.store.history.clear();
                let _ = self.store.save_history();
            }
            "clear_memory" => {
                self.store.memory = store::Memory::default();
                if let Err(e) = self.store.save_memory() {
                    self.note = Some(e);
                }
                if let Some(x) = &self.session {
                    x.ask(Ask::Memory(String::new()));
                }
            }
            "try_voice" => {
                let x = &self.store.settings;
                self.host.speak(
                    "This is how I sound. Hold the talk shortcut and tell me what to do.",
                    &x.voice,
                    x.voice_rate,
                );
            }
            "show" => self.host.show(s("page")),
            "logs" => {
                let dir = self.store.dir().join("logs");
                self.host
                    .open_url(&format!("file://{}", dir.to_string_lossy().replace(' ', "%20")));
            }
            "link" => {
                // Only the addresses this app shows, whatever a page asks for.
                let url = s("url");
                if HELP_URLS.contains(&url) || PROVIDERS.iter().any(|p| !p.key_url.is_empty() && p.key_url == url) {
                    self.host.open_url(url);
                } else if url == "mic-settings" {
                    self.host.sound_settings();
                }
            }
            "retry" => {
                self.launch = None;
                self.brain_up();
            }
            "onboarded" => {
                self.store.settings.onboarded = true;
                self.save();
                self.brain_up();
            }
            // A page wants fresh facts: the state goes out after every request.
            "look" => {}
            "quit" => self.quit = true,
            other => eprintln!("a window asked for something unknown: {other:?}"),
        }
    }

    fn consent(&mut self, yes: bool, with_live: bool) {
        let wants = self.consent_for.take();
        if !yes {
            return;
        }
        let live = with_live || matches!(wants, Some(Wants::Live));
        let mut ok = self.store.settings.consent.take().unwrap_or_default();
        for r in self.recipients(live) {
            if !ok.contains(&r) {
                ok.push(r);
            }
        }
        self.store.settings.consent = Some(ok);
        self.save();
        match wants {
            Some(Wants::Text(t, replay)) => self.ask_text(&t, replay),
            Some(Wants::Live) => self.set_live(true),
            // The shortcut is no longer held: they press it again.
            Some(Wants::Talk) | None => self.connect(),
        }
    }

    fn set_mode(&mut self, mode: &str, agree: bool) {
        let Some(m) = Mode::parse(mode).filter(|m| *m != Mode::Guide) else {
            return;
        };
        if m == Mode::Drive {
            if !agree && !self.store.settings.drive_consent {
                return; // the window asks first
            }
            self.store.settings.drive_consent = true;
        }
        self.store.settings.mode = m.as_str().into();
        self.note = None;
        self.save();
        self.after_change();
    }

    /// Settings the running session does not know yet: open a new one.
    fn after_change(&mut self) {
        let live = self.live;
        self.drop_session();
        if !self.store.settings.onboarded && self.brain.is_none() {
            return;
        }
        self.brain_up();
        if live {
            if self.missing_key(true).is_some() || !self.agreed(true) {
                self.live_end();
            } else {
                let provider = self.store.settings.live_provider.clone();
                self.ask(Ask::Live { provider });
            }
        } else if self.brain.is_some() && self.agreed(false) {
            self.connect();
        }
    }

    fn set(&mut self, key: &str, v: &Value) {
        let text = v.as_str().map(|s| s.trim().chars().take(200).collect::<String>());
        let flag = v.as_bool();
        let s = &mut self.store.settings;
        let mut again = false;
        match (key, text, flag, v.as_f64()) {
            ("provider", Some(t), ..) if PROVIDERS.iter().any(|p| p.name == t) => {
                if s.provider != t {
                    s.provider = t;
                    s.model.clear();
                }
                again = true;
            }
            ("model", Some(t), ..) => {
                s.model = t;
                again = true;
            }
            ("live_provider", Some(t), ..) if LIVE_MODELS.iter().any(|m| m.0 == t) => {
                s.live_provider = t;
                again = true;
            }
            ("private_app", Some(t), ..) => {
                s.private_app = t;
                again = true;
            }
            ("voice_language", Some(t), ..) if LANGUAGES.iter().any(|l| l.0 == t) => {
                s.voice_language = t;
                again = true;
            }
            ("voice", Some(t), ..) => s.voice = t,
            ("microphone", Some(t), ..) => s.microphone = t,
            ("voice_rate", _, _, Some(r)) => s.voice_rate = r.clamp(0.5, 2.0),
            ("ask_first", _, Some(b), _) => {
                s.ask_first = b;
                again = true;
            }
            ("drawings_visible", _, Some(b), _) => {
                s.drawings_visible = b;
                again = true;
            }
            ("live_voice", _, Some(b), _) => {
                s.live_voice = b;
                again = true;
            }
            ("memory", _, Some(b), _) => {
                s.memory = b;
                again = true;
            }
            ("show_companion", _, Some(b), _) => s.show_companion = b,
            ("follow_pointer", _, Some(b), _) => s.follow_pointer = b,
            ("speak_replies", _, Some(b), _) => s.speak_replies = b,
            ("autostart", _, Some(b), _) => match self.host.autostart(b) {
                Ok(()) => s.autostart = b,
                Err(e) => self.note = Some(e),
            },
            ("talk_key" | "open_key" | "live_key", Some(t), ..) => {
                let Some(h) = Hotkey::parse(&t) else {
                    self.note = Some("That key cannot be used as a shortcut.".into());
                    return;
                };
                let taken = [
                    ("talk_key", &s.talk_key),
                    ("open_key", &s.open_key),
                    ("live_key", &s.live_key),
                ]
                .iter()
                .any(|(k, v)| *k != key && **v == h.text());
                let why = h
                    .problem()
                    .or_else(|| taken.then(|| "Each shortcut has to be different.".into()));
                if why.is_some() {
                    self.note = why;
                    return;
                }
                match key {
                    "talk_key" => s.talk_key = h.text(),
                    "open_key" => s.open_key = h.text(),
                    _ => s.live_key = h.text(),
                }
                self.note = None;
                self.register();
            }
            _ => {
                eprintln!("a window set something unknown: {key}");
                return;
            }
        }
        self.look();
        self.save();
        if again {
            self.after_change();
        }
    }

    fn save_key(&mut self, name: &str, value: &str) {
        let key: String = value.chars().filter(|c| !c.is_whitespace()).collect();
        if key.is_empty() || !providers::key_names().contains(&name) {
            return;
        }
        if !key.is_ascii() || key.len() > 500 {
            self.key_note = Some((
                name.into(),
                "That does not look like a key. Copy it again and paste it here.".into(),
                false,
            ));
            return;
        }
        self.key_note = Some((name.into(), "Checking the key…".into(), true));
        let (tx, host, name) = (self.tx.clone(), self.host.clone(), name.to_string());
        std::thread::spawn(move || {
            let verdict = host.check_key(&name, &key);
            let _ = tx.send(In::KeyChecked { name, key, verdict });
        });
    }

    fn key_checked(&mut self, name: String, key: String, v: Verdict) {
        match v {
            Verdict::Valid | Verdict::Limited => self.key_saved(&name, &key, v.message()),
            Verdict::Refused => self.key_note = Some((name, v.message().into(), false)),
            Verdict::Unreachable => {
                self.key_note = Some((name.clone(), v.message().into(), false));
                self.unchecked = Some((name, key));
            }
        }
    }

    fn key_saved(&mut self, name: &str, key: &str, note: &str) {
        self.unchecked = None;
        match self.host.set_key(name, Some(key)) {
            Ok(()) => {
                self.key_note = Some((name.into(), note.into(), true));
                self.problem = None;
                self.after_change();
            }
            Err(e) => self.key_note = Some((name.into(), e, false)),
        }
    }

    // ------------------------------------------------------------ snapshot

    fn publish(&mut self) {
        let now = self.snapshot();
        // Only what changed: the history alone can be long.
        let changed: serde_json::Map<String, Value> = now
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, v)| self.last.get(k) != Some(v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !changed.is_empty() {
            self.host.publish(&Value::Object(changed));
            self.last = now;
        }
    }

    fn snapshot(&self) -> Value {
        let s = &self.store.settings;
        let confirm = self.overlay.lock().buddy.confirm.as_ref().map(|c| c.summary.clone());
        let keys: serde_json::Map<String, Value> = providers::key_names()
            .into_iter()
            .map(|k| (k.to_string(), json!(self.host.key(k).is_some())))
            .collect();
        let consent = self.consent_for.as_ref().map(|w| {
            let live = matches!(w, Wants::Live);
            let app = (!s.private_app.is_empty()).then_some(s.private_app.as_str());
            json!({"text": providers::disclosure(&self.recipients(live), app, s.memory), "live": live})
        });
        let (status, why) = match &self.status {
            Status::Off => ("off", None),
            Status::Starting => ("starting", None),
            Status::Ready => ("ready", None),
            Status::Failed(e) => ("failed", Some(e)),
        };
        let show = |k: &str| Hotkey::parse(k).map(|h| h.display());
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "settings": s,
            "mode": self.mode().as_str(),
            "status": status,
            "why": why,
            "label": self.label,
            "detail": self.detail,
            "connected": self.connected,
            "listening": self.listening,
            "live": self.live,
            "live_on": self.live_on,
            "heard": self.heard,
            "said": self.said,
            "answer": self.answer,
            "problem": self.problem,
            "note": self.note,
            "consent": consent,
            "confirm": confirm,
            "keys": keys,
            "key_note": self.key_note.as_ref().map(|(n, t, ok)| json!({"name": n, "text": t, "ok": ok})),
            "unchecked": self.unchecked.as_ref().map(|u| &u.0),
            "needs_key": self.missing_key(false).map(|k| k.0),
            "live_needs_key": self.missing_key(true).map(|k| k.0),
            "task": self.task,
            "history": self.store.history,
            "memory": self.store.memory,
            "providers": PROVIDERS,
            "live_models": LIVE_MODELS,
            "languages": LANGUAGES,
            "mics": self.host.mics(),
            "mic_allowed": self.host.mic_allowed(),
            "voices": self.host.voices(),
            "shortcuts": {"talk": show(&s.talk_key), "open": show(&s.open_key), "live": show(&s.live_key)},
            "shortcut_problems": self.key_problems,
            "recipients": self.recipients(true),
        })
    }
}

const LANGUAGES: [(&str, &str); 13] = [
    ("", "Detect automatically"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("pt", "Portuguese (Brazil)"),
    ("ar", "Arabic"),
    ("bn", "Bangla"),
    ("hi", "Hindi"),
    ("zh", "Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("ru", "Russian"),
];

/// Why Live ended, short for the companion and whole for the window.
fn live_problem(e: &str) -> (&'static str, String) {
    let l = e.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|w| l.contains(w));
    if has(&["429", "quota", "exhausted", "rate"]) {
        return (
            "Live is out of quota",
            "The Live model says your key is over its limit. Wait a little, or use a key with more quota.".into(),
        );
    }
    if has(&["401", "403", "api key", "api_key", "permission", "unauthorized"]) {
        return (
            "Live refused the key",
            "The Live model refused your key. Check it in Settings, Models.".into(),
        );
    }
    ("Live stopped", format!("Live stopped: {e}"))
}
