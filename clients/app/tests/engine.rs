//! The whole app without its windows: a saved key, consent, the brain, Live
//! and push to talk, on a computer made of data.

use std::any::Any;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_app::engine::{Engine, Host, Hot, In, MicChunk, Verdict};
use freefall_app::fake::{Fake, app, node};
use freefall_app::hotkey::Hotkey;
use freefall_app::overlay::scene::Scene;
use freefall_app::platform::{Focus, Platform};
use freefall_app::session::Overlay;
use freefall_app::store::Store;
use serde_json::{Value, json};

#[derive(Default)]
struct Seen {
    state: serde_json::Map<String, Value>,
    keys: std::collections::HashMap<String, String>,
    shown: Vec<String>,
    quit: bool,
    mics: usize,
}

struct TestHost {
    pc: Fake,
    python: PathBuf,
    seen: Arc<Mutex<Seen>>,
}

/// Talks without a pause until it is dropped.
struct Talking(Arc<Mutex<bool>>);

impl Drop for Talking {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = false;
    }
}

impl Host for TestHost {
    fn platform(&self) -> Arc<dyn Platform> {
        Arc::new(self.pc.clone())
    }
    fn key(&self, name: &str) -> Option<String> {
        self.seen.lock().unwrap().keys.get(name).cloned()
    }
    fn set_key(&self, name: &str, value: Option<&str>) -> Result<(), String> {
        let keys = &mut self.seen.lock().unwrap().keys;
        match value {
            Some(v) => keys.insert(name.into(), v.into()),
            None => keys.remove(name),
        };
        Ok(())
    }
    fn check_key(&self, _: &str, key: &str) -> Verdict {
        if key == "wrong" {
            Verdict::Refused
        } else {
            Verdict::Valid
        }
    }
    fn python(&self) -> Option<PathBuf> {
        Some(self.python.clone())
    }
    fn mic(&self, _: &str, mut to: Box<dyn FnMut(MicChunk) + Send>) -> Result<Box<dyn Any + Send>, String> {
        self.seen.lock().unwrap().mics += 1;
        let on = Arc::new(Mutex::new(true));
        let t = Talking(on.clone());
        std::thread::spawn(move || {
            let pcm: Vec<u8> = (0..960)
                .flat_map(|i| (((i as f32 * 0.08).sin() * 9000.0) as i16).to_le_bytes())
                .collect();
            while *on.lock().unwrap() {
                to(Ok((pcm.clone(), 0.6)));
                std::thread::sleep(Duration::from_millis(40));
            }
        });
        Ok(Box::new(t))
    }
    fn mics(&self) -> Vec<String> {
        vec![]
    }
    fn play(&self, _: Vec<u8>) {}
    fn speak(&self, _: &str, _: &str, _: f64) {}
    fn hush(&self) {}
    fn sounding(&self) -> bool {
        false
    }
    fn voices(&self) -> Vec<String> {
        vec![]
    }
    fn shortcuts(&self, _: [Option<Hotkey>; 3]) -> Vec<String> {
        vec![]
    }
    fn autostart(&self, _: bool) -> Result<(), String> {
        Ok(())
    }
    fn copy(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn publish(&self, changed: &Value) {
        let changed = changed.as_object().cloned().unwrap_or_default();
        self.seen.lock().unwrap().state.extend(changed);
    }
    fn show(&self, page: &str) {
        self.seen.lock().unwrap().shown.push(page.into());
    }
    fn open_url(&self, _: &str) {}
    fn quit(&self) {
        self.seen.lock().unwrap().quit = true;
    }
}

struct Model(Child);

impl Drop for Model {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct App {
    pc: Fake,
    seen: Arc<Mutex<Seen>>,
    tx: Sender<In>,
    dir: PathBuf,
    _model: Model,
}

impl App {
    fn ui(&self, v: Value) {
        self.tx.send(In::Ui(v)).unwrap();
    }

    fn until(&self, what: &str, done: impl Fn(&Seen, &[String]) -> bool) {
        let start = Instant::now();
        loop {
            if done(&self.seen.lock().unwrap(), &self.pc.world().done) {
                return;
            }
            if start.elapsed() > Duration::from_secs(25) {
                let mut state = self.seen.lock().unwrap().state.clone();
                state.retain(|k, _| !["providers", "languages", "settings", "history"].contains(&k.as_str()));
                panic!(
                    "never: {what}\ndone: {:#?}\nstate: {}\nbrain: {}",
                    self.pc.world().done,
                    serde_json::to_string_pretty(&state).unwrap(),
                    std::fs::read_to_string(self.dir.join("home/logs/brain.log")).unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn start(script: &Value) -> Option<App> {
    let Ok(python) = std::env::var("DRIVON_TEST_PYTHON") else {
        eprintln!("skipped: set DRIVON_TEST_PYTHON to run the app against the brain");
        return None;
    };
    let dir = std::env::temp_dir().join(format!("drivon-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    let mut child = Command::new(&python)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_openai.py"))
        .arg(dir.join("script.json"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let port = lines.next().unwrap().unwrap();
    std::thread::spawn(move || lines.map_while(Result::ok).for_each(drop));
    let pc = Fake::default();
    let notes = app(7001, "Notepad");
    pc.world().nodes = vec![node("button", "Save", &notes, [100, 100, 80, 30])];
    pc.world().focus = Some(Focus {
        role: "field".into(),
        title: "Text editor".into(),
        context: None,
        program: None,
    });
    pc.world().pressable.push([100.0, 100.0, 80.0, 30.0]);
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = TestHost {
        pc: pc.clone(),
        python: python.into(),
        seen: seen.clone(),
    };
    let tx = Engine::start(
        Store::open(&dir.join("home")),
        Arc::new(host),
        Overlay::new(Scene::default(), || {}),
        vec![("FREEFALL_OPENAI_BASE_URL".into(), format!("http://127.0.0.1:{port}/v1"))],
    );
    Some(App {
        pc,
        seen,
        tx,
        dir,
        _model: Model(child),
    })
}

#[test]
fn from_the_first_run_to_a_click_while_talking() {
    let Some(a) = start(&json!({
        "live": [{"after_chunks": 15, "lines": ["click @\"Save\""]}],
        "say": {"write hello": ["open \"Notepad\"\ntype \"hello to you\"\ndone \"typed it\"\n"]},
    })) else {
        return;
    };
    // First run: nothing starts and nothing is sent before a key and a yes.
    a.until("the first run shows", |s, _| s.shown == ["onboarding"]);
    a.ui(json!({"do": "set", "key": "provider", "value": "OpenAI"}));
    a.ui(json!({"do": "set", "key": "live_provider", "value": "openai-realtime:gpt-realtime-2.1"}));
    a.ui(json!({"do": "save_key", "name": "OPENAI_API_KEY", "value": "wrong"}));
    a.until("a wrong key is refused", |s, _| s.state["key_note"]["ok"] == false);
    a.ui(json!({"do": "save_key", "name": "OPENAI_API_KEY", "value": " sk-test\n"}));
    a.until("the key is saved", |s, _| {
        s.keys.get("OPENAI_API_KEY").is_some_and(|k| k == "sk-test")
    });
    a.ui(json!({"do": "onboarded"}));
    a.until("the brain runs", |s, _| s.state["status"] == "ready");
    assert_eq!(
        a.seen.lock().unwrap().state["connected"],
        false,
        "connected before the user agreed"
    );

    // Live asks who may get the voice, then acts while the user still talks.
    a.ui(json!({"do": "live", "on": true}));
    a.until("it asks first", |s, _| {
        s.state["consent"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("OpenAI"))
    });
    assert_eq!(a.seen.lock().unwrap().mics, 0, "listened before the user agreed");
    a.ui(json!({"do": "consent", "on": true}));
    a.until("Live is on", |s, _| s.state["live_on"] == true);
    a.until("it pressed Save", |_, done| {
        done.iter().any(|d| d.starts_with("press at"))
    });
    assert_eq!(a.seen.lock().unwrap().state["live"], true, "the user was still talking");
    a.ui(json!({"do": "live", "on": false}));
    a.until("Live went into the history", |s, _| {
        s.state["live"] == false && s.state["history"][0]["steps"][0]["ok"] == true
    });

    // A typed task in an app it opens itself: it knows which field has the
    // keyboard there, so it does not ask. Its answer, and the memory of it.
    a.ui(json!({"do": "ask", "text": "write hello"}));
    a.until("it typed", |_, done| {
        done.iter().any(|d| d.contains("unicode 12 chars"))
    });
    a.until("it remembers", |s, _| s.state["memory"]["tasks"][0] == "write hello");
    a.until("the task ended", |s, _| {
        s.state["task"].is_null() && s.state["history"][0]["title"] == "write hello"
    });

    // A replay plans the same task and touches nothing.
    let before = a.pc.world().done.iter().filter(|d| d.contains("chars")).count();
    let id = a.seen.lock().unwrap().state["history"][0]["id"].clone();
    a.ui(json!({"do": "replay", "id": id}));
    a.until("it was planned again", |s, _| {
        s.state["history"][0]["mode"] == "dry-run" && !s.state["history"][0]["steps"].as_array().unwrap().is_empty()
    });
    assert_eq!(a.pc.world().done.iter().filter(|d| d.contains("chars")).count(), before);

    // Push to talk opens the microphone only while the key is held.
    a.tx.send(In::Hot(Hot::TalkDown)).unwrap();
    a.until("it listens", |s, _| s.state["listening"] == true);
    a.tx.send(In::Hot(Hot::TalkUp)).unwrap();
    a.until("it stopped listening", |s, _| s.state["listening"] == false);

    // Drive needs its own yes.
    a.ui(json!({"do": "mode", "mode": "drive"}));
    a.ui(json!({"do": "mode", "mode": "drive", "agree": true}));
    a.until("Drive is on", |s, _| {
        s.state["mode"] == "drive" && s.state["settings"]["drive_consent"] == true
    });
    a.tx.send(In::Quit).unwrap();
    a.until("it quit", |s, _| s.quit);
    let _ = std::fs::remove_dir_all(&a.dir);
}
