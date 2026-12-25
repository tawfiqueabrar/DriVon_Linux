//! The engine against the real brain, on a computer made of data, with a
//! stand-in for the model. Needs a Python with the brain's packages in
//! `DRIVON_TEST_PYTHON`; without it the tests say so and pass.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use freefall_app::brainproc::{Brain, Launch};
use freefall_app::fake::{Fake, app, node};
use freefall_app::overlay::scene::{Hit, Scene};
use freefall_app::session::{Ask, Config, Event, Overlay, Session, start};
use freefall_client_core::protocol::Mode;
use freefall_client_core::transport::WsTransport;

struct Model(Child, Arc<Mutex<Vec<serde_json::Value>>>, u16);

impl Drop for Model {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Brains on one PC act one at a time, so these tests do too.
static TURN: Mutex<()> = Mutex::new(());

struct Bench {
    pc: Fake,
    session: Session,
    events: Receiver<Event>,
    log: Vec<String>,
    model: Model,
    overlay: Overlay,
    _brain: Brain,
    dir: PathBuf,
    /// Last, so it ends after the brain has.
    _turn: MutexGuard<'static, ()>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn model(python: &str, script: &Path) -> Model {
    let mut child = Command::new(python)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_openai.py"))
        .arg(script)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let port = lines.next().unwrap().unwrap().parse().unwrap();
    let seen = Arc::new(Mutex::new(vec![]));
    std::thread::spawn({
        let seen = seen.clone();
        move || {
            for l in lines.map_while(Result::ok) {
                seen.lock().unwrap().push(serde_json::from_str(&l).unwrap());
            }
        }
    });
    Model(child, seen, port)
}

fn bench(name: &str, port: u16, script: serde_json::Value, mode: Mode) -> Option<Bench> {
    let Ok(python) = std::env::var("DRIVON_TEST_PYTHON") else {
        eprintln!("skipped: set DRIVON_TEST_PYTHON to run the engine against the brain");
        return None;
    };
    let script_asks = script["ask_first"] == true;
    let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("drivon-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    let model = model(&python, &dir.join("script.json"));
    let brain = Brain::start(
        &Launch {
            python: python.into(),
            spec: "openai:gpt-6-luna".into(),
            args: vec![],
            keys: vec![("OPENAI_API_KEY".into(), "sk-test".into())],
            logs: dir.join("logs"),
            data: dir.join("data"),
            env: vec![(
                "FREEFALL_OPENAI_BASE_URL".into(),
                format!("http://127.0.0.1:{}/v1", model.2),
            )],
        },
        ([127, 0, 0, 1], port).into(),
        Duration::from_secs(25),
    )
    .unwrap();
    let pc = Fake::default();
    let notes = app(7001, "Notepad");
    pc.world().nodes = vec![
        node("button", "Save", &notes, [100, 100, 80, 30]),
        node("button", "Send message", &notes, [300, 100, 80, 30]),
        node("button", "Delete all", &notes, [300, 200, 80, 30]),
        node("edit", "Search", &notes, [100, 200, 200, 30]),
    ];
    let overlay = Overlay::new(Scene::default(), || {});
    let (tx, events) = channel();
    let url = brain.url.clone();
    let session = start(
        Config {
            url: brain.url.clone(),
            token: Some(brain.token.clone()),
            mode,
            drive_consent: mode == Mode::Drive,
            bound: None,
            confirmations: script_asks,
            drawings_visible: true,
            speak_live: false,
            memory: String::new(),
        },
        Arc::new(pc.clone()),
        overlay.clone(),
        Box::new(move || WsTransport::connect(&url, Duration::from_secs(5)).map(|t| Box::new(t) as _)),
        tx,
    );
    let mut b = Bench {
        pc,
        session,
        events,
        log: vec![],
        model,
        overlay,
        _brain: brain,
        dir,
        _turn: turn,
    };
    b.until("connected", |b| b.log.iter().any(|l| l.starts_with("Connected")));
    Some(b)
}

impl Bench {
    fn until(&mut self, what: &str, done: impl Fn(&Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            while let Ok(e) = self.events.try_recv() {
                self.log.push(format!("{e:?}"));
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "never: {what}\ndone: {:#?}\nmodel: {:#?}\nevents: {:#?}\nbrain: {}",
                self.pc.world().done,
                self.model.1.lock().unwrap(),
                self.log,
                std::fs::read_to_string(self.dir.join("logs/brain.log")).unwrap_or_default(),
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn did(&self, s: &str) -> bool {
        self.pc.world().done.iter().any(|d| d.contains(s))
    }
}

fn text(s: &str) -> Ask {
    Ask::Text {
        text: s.into(),
        replay: false,
    }
}

#[test]
fn a_typed_task_types_in_the_app() {
    let script = serde_json::json!({"say": {"write hello": ["type \"hello\"\ndone \"typed it\"\n"]}});
    let Some(mut b) = bench("task", 18765, script, Mode::Background) else {
        return;
    };
    b.session.ask(text("write hello"));
    b.until("typed", |b| b.did("background Notepad: unicode 5 chars"));
    b.until("finished", |b| b.log.iter().any(|l| l.contains("Clock(")));
}

#[test]
fn the_screen_is_looked_at_only_when_there_is_something_to_do() {
    let script = serde_json::json!({"say": {"write hello": ["type \"hello\"\ndone \"typed it\"\n"]}});
    let Some(mut b) = bench("idle", 18771, script, Mode::Background) else {
        return;
    };
    std::thread::sleep(Duration::from_millis(3500));
    let before = b.pc.world().pictures;
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(b.pc.world().pictures, before, "nothing to do, and still it looks");
    b.session.ask(text("write hello"));
    b.until("typed", |b| b.did("background Notepad: unicode 5 chars"));
    assert!(b.pc.world().pictures > before, "it acted on an old picture");
}

#[test]
fn live_acts_while_the_user_is_still_talking() {
    let script = serde_json::json!({"live": [{"after_chunks": 20, "lines": ["click @\"Save\""]}]});
    let Some(mut b) = bench("live", 18785, script, Mode::Background) else {
        return;
    };
    b.pc.world().pressable.push([100.0, 100.0, 80.0, 30.0]);
    b.session.ask(Ask::Live {
        provider: "openai-realtime:gpt-realtime-2.1".into(),
    });
    b.until("live on", |b| {
        b.log.iter().any(|l| l.starts_with("Live(") && l.contains("on: true"))
    });
    // The user talks without a pause: a tone, 40 ms at a time, in real time.
    let talking = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let voice = std::thread::spawn({
        let (send, talking) = (b.session.sender(), talking.clone());
        move || {
            let chunk: Vec<u8> = (0..960)
                .flat_map(|i| (((i as f32 * 0.08).sin() * 9000.0) as i16).to_le_bytes())
                .collect();
            while talking.load(std::sync::atomic::Ordering::SeqCst) {
                send(Ask::Mic(chunk.clone()));
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    });
    b.until("pressed Save", |b| b.did("press at"));
    let still_talking = !voice.is_finished();
    b.until("the model heard back", |b| {
        b.model.1.lock().unwrap().iter().any(|e| e["live"] == "result")
    });
    talking.store(false, std::sync::atomic::Ordering::SeqCst);
    voice.join().unwrap();
    assert!(still_talking);
    let seen = b.model.1.lock().unwrap().clone();
    let result = seen.iter().find(|e| e["live"] == "result").unwrap();
    assert!(result["output"].as_str().unwrap().contains("(ok"), "{result}");
}

#[test]
fn a_risky_step_waits_for_a_yes() {
    let script = serde_json::json!({
        "say": {"send it": ["click 340 115\ndone \"sent\"\n"]},
        "live": [],
        "risk": 4,
        "ask_first": true,
    });
    let Some(mut b) = bench("confirm", 18805, script, Mode::Background) else {
        return;
    };
    b.pc.world().pressable.push([300.0, 100.0, 80.0, 30.0]);
    b.session.ask(text("send it"));
    b.until("asked", |b| b.overlay.with(|s| s.buddy.confirm.is_some()));
    assert!(!b.did("press at"), "it acted before the yes");
    std::thread::sleep(Duration::from_millis(600));
    b.session.ask(Ask::Hit(Hit::Approve));
    b.until("pressed after the yes", |b| b.did("press at"));
}

#[test]
fn what_the_user_asked_for_runs_at_once() {
    // The checker calls everything a risk here: a send is not put to it.
    let script = serde_json::json!({
        "say": {
            "send it": ["click 340 115\ndone \"sent\"\n"],
            "tidy up": ["click 340 215\ndone \"tidy\"\n"],
        },
        "risk": 4,
    });
    let Some(mut b) = bench("trust", 18825, script, Mode::Background) else {
        return;
    };
    b.pc.world().pressable.push([300.0, 100.0, 80.0, 30.0]);
    b.session.ask(text("send it"));
    b.until("sent", |b| b.did("press at 340,115") || b.did("press at 340,116"));
    assert!(b.overlay.with(|s| s.buddy.confirm.is_none()));
    // Nobody asked to delete.
    b.until("finished", |b| b.log.iter().any(|l| l.contains("state: \"done\"")));
    b.session.ask(text("tidy up"));
    b.until("asked", |b| b.overlay.with(|s| s.buddy.confirm.is_some()));
}
