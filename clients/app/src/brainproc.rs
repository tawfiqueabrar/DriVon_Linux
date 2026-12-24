//! Starts, watches and stops the bundled Python brain.
//!
//! The brain is always this app's own: it gets a fresh owner token, only the
//! keys the chosen models need, and a pipe that ends it when the app ends.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use freefall_client_core::owner::{self, Listener, Place};

use crate::providers;

pub const PORT: u16 = 8765;
pub const START_WAIT: Duration = Duration::from_secs(25);

/// What the brain runs with. When any of it changes, the brain restarts.
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub python: PathBuf,
    /// `vendor:model`.
    pub spec: String,
    /// More `serve` arguments (speech to text, language).
    pub args: Vec<String>,
    /// Name and value of each key.
    pub keys: Vec<(String, String)>,
    pub logs: PathBuf,
    pub data: PathBuf,
    /// Other environment variables (tests point the brain at a local model).
    pub env: Vec<(String, String)>,
}

pub struct Brain {
    child: Child,
    pub addr: SocketAddr,
    pub url: String,
    pub token: String,
    log: PathBuf,
}

/// The Python that the package puts next to the app: `<dir>/drivon` and
/// `<dir>/brain/python/bin/python3`.
pub fn bundled_python(exe: &Path) -> Option<PathBuf> {
    let beside = exe.parent()?;
    [Some(beside), beside.parent()]
        .into_iter()
        .flatten()
        .map(|d| d.join("brain/python/bin/python3"))
        .find(|p| p.is_file())
}

/// `brain.log`, with the last three runs kept as `brain.1.log` to `brain.3.log`.
fn open_log(dir: &Path) -> Result<(PathBuf, File), String> {
    fs::create_dir_all(dir).map_err(|e| format!("Cannot create the log folder {}: {e}", dir.display()))?;
    let name = |n: u32| match n {
        0 => dir.join("brain.log"),
        n => dir.join(format!("brain.{n}.log")),
    };
    for n in (0..3).rev() {
        let _ = fs::rename(name(n), name(n + 1)); // the first runs have none yet
    }
    let file = File::create(name(0)).map_err(|e| format!("Cannot write {}: {e}", name(0).display()))?;
    Ok((name(0), file))
}

fn tail(path: &Path) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(8192)));
    let mut bytes = vec![];
    let _ = f.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Why the brain stopped, in plain words.
pub fn explain(log: &str) -> String {
    let has = |words: &[&str]| words.iter().any(|w| log.contains(w));
    if has(&["No module named", "ModuleNotFoundError", "DLL load failed"]) {
        return "DriVon's built-in brain is damaged. Install DriVon again.".into();
    }
    if has(&["already in use", "10048", "Only one usage of each socket"]) {
        return "The brain's port is taken by another program. Quit it, then try again.".into();
    }
    match log.lines().rev().map(str::trim).find(|l| !l.is_empty()) {
        Some(last) => format!("The brain stopped: {}", last.chars().take(160).collect::<String>()),
        None => "The brain did not start. See brain.log in the logs folder.".into(),
    }
}

fn command(l: &Launch, addr: SocketAddr, token: &str) -> Command {
    let mut cmd = Command::new(&l.python);
    cmd.args(["-I", "-B", "-u", "-m", "freefall.cli", "serve", "--host"])
        .arg(addr.ip().to_string())
        .arg("--port")
        .arg(addr.port().to_string())
        .arg("--app-provider")
        .arg(&l.spec)
        .args(&l.args);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(providers::is_inherited_key) {
            cmd.env_remove(name);
        }
    }
    let names: Vec<&str> = l.keys.iter().map(|(k, _)| k.as_str()).collect();
    cmd.envs(l.keys.iter().map(|(k, v)| (k, v)))
        .env("FREEFALL_APP_KEYS", names.join(","))
        .env("FREEFALL_DATA_DIR", &l.data)
        .env("FREEFALL_EXIT_WITH_APP", "1")
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONUTF8", "1")
        .env(owner::TOKEN_ENV, token)
        .envs(l.env.iter().map(|(k, v)| (k, v)));
    cmd
}

impl Brain {
    /// Start the brain at `asked`, or at the next free port when another
    /// program holds that one, and wait until it listens.
    pub fn start(l: &Launch, asked: SocketAddr, wait: Duration) -> Result<Brain, String> {
        // Someone else's brain has other keys and another owner: never use it.
        let probe = |a| match owner::listener(a, Duration::from_millis(400)) {
            Listener::Freefall => Listener::Other,
            l => l,
        };
        let addr = match owner::place(asked, &probe)? {
            Place::Start { addr, .. } | Place::Use(addr) => addr,
        };
        fs::create_dir_all(&l.data).map_err(|e| format!("Cannot create {}: {e}", l.data.display()))?;
        let token = owner::random_hex()?;
        let (log, out) = open_log(&l.logs)?;
        let err = out
            .try_clone()
            .map_err(|e| format!("Cannot write the brain's log: {e}"))?;
        let child = command(l, addr, &token)
            .stdin(Stdio::piped())
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("DriVon could not start its brain ({}): {e}", l.python.display()))?;
        let mut brain = Brain {
            child,
            addr,
            url: owner::url(addr),
            token,
            log,
        };
        let start = Instant::now();
        loop {
            if let Some(why) = brain.exited() {
                return Err(why);
            }
            if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
                return Ok(brain);
            }
            if start.elapsed() > wait {
                return Err(format!(
                    "The brain did not answer within {} seconds. See {}.",
                    wait.as_secs(),
                    brain.log.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Why the brain ended, once it has.
    pub fn exited(&mut self) -> Option<String> {
        self.child.try_wait().ok().flatten()?;
        Some(explain(&tail(&self.log)))
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        // The closed pipe asks it to end; it gets a moment to end its session.
        drop(self.child.stdin.take());
        for _ in 0..15 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_explained_in_plain_words() {
        assert!(explain("Traceback\nModuleNotFoundError: No module named 'httpx'\n").contains("Install DriVon again"));
        assert!(explain("OSError: [WinError 10048] Only one usage").contains("port is taken"));
        assert_eq!(
            explain("note: x\nerror: bad config\n\n"),
            "The brain stopped: error: bad config"
        );
        assert!(explain("").contains("did not start"));
    }

    #[test]
    fn the_last_three_logs_are_kept() {
        let dir = std::env::temp_dir().join(format!("drivon-logs-{}", std::process::id()));
        for i in 0..5 {
            let (path, _) = open_log(&dir).unwrap();
            fs::write(path, i.to_string()).unwrap();
        }
        let read = |n: &str| fs::read_to_string(dir.join(n)).unwrap();
        assert_eq!(
            (read("brain.log"), read("brain.1.log"), read("brain.3.log")),
            ("4".into(), "3".into(), "1".into())
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        fs::remove_dir_all(&dir).unwrap();
    }
}
