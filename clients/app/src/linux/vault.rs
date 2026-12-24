//! API keys in the desktop's own password store (GNOME Keyring, KWallet and
//! others, over the Secret Service). A computer without one keeps them in a
//! file only the user can read. Never in a log.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.secrets";
const PATH: &str = "/org/freedesktop/secrets";
const IFACE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "/org/freedesktop/secrets/aliases/default";
/// The user may be typing the store's password.
const PROMPT: Duration = Duration::from_secs(120);

/// (session, parameters, value, content type)
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

struct Store {
    conn: Connection,
    session: OwnedObjectPath,
}

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("password store: {err}")
}

fn attributes(name: &str) -> HashMap<&str, &str> {
    HashMap::from([("application", "DriVon"), ("key", name)])
}

impl Store {
    fn open() -> Result<Store, String> {
        let conn = zbus::blocking::connection::Builder::session()
            .map_err(e)?
            .method_timeout(Duration::from_secs(10))
            .build()
            .map_err(e)?;
        // "plain": the value goes over the user's own bus, as other apps do it.
        let (_, session): (OwnedValue, OwnedObjectPath) = conn
            .call_method(
                Some(SERVICE),
                PATH,
                Some(IFACE),
                "OpenSession",
                &("plain", Value::from("")),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        let s = Store { conn, session };
        let has: OwnedObjectPath = s.ask(PATH, IFACE, "ReadAlias", &("default",))?;
        if has.as_str() == "/" {
            return Err("password store: it has no place for keys yet".into());
        }
        Ok(s)
    }

    fn ask<B, R>(&self, path: &str, iface: &str, method: &str, body: &B) -> Result<R, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: serde::de::DeserializeOwned + zbus::zvariant::Type,
    {
        self.conn
            .call_method(Some(SERVICE), path, Some(iface), method, body)
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)
    }

    /// Some answers need the user first: show the store's own question.
    fn prompt(&self, path: &OwnedObjectPath) -> Result<(), String> {
        if path.as_str() == "/" {
            return Ok(());
        }
        let p = zbus::blocking::Proxy::new(&self.conn, SERVICE, path.clone(), "org.freedesktop.Secret.Prompt")
            .map_err(e)?;
        let mut done = p.receive_signal("Completed").map_err(e)?;
        p.call_method("Prompt", &("",)).map_err(e)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(done.next());
        });
        let m = rx
            .recv_timeout(PROMPT)
            .ok()
            .flatten()
            .ok_or("password store: its question was not answered")?;
        let (dismissed, _): (bool, OwnedValue) = m.body().deserialize().map_err(e)?;
        if dismissed {
            Err("password store: it stayed locked".into())
        } else {
            Ok(())
        }
    }

    fn unlock(&self, what: &[OwnedObjectPath]) -> Result<(), String> {
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = self.ask(PATH, IFACE, "Unlock", &(what,))?;
        self.prompt(&prompt)
    }

    fn items(&self, name: &str) -> Result<Vec<OwnedObjectPath>, String> {
        let (open, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            self.ask(PATH, IFACE, "SearchItems", &(attributes(name),))?;
        if open.is_empty() && !locked.is_empty() {
            self.unlock(&locked)?;
            return Ok(locked);
        }
        Ok(open)
    }

    fn get(&self, name: &str) -> Result<Option<String>, String> {
        let Some(item) = self.items(name)?.into_iter().next() else {
            return Ok(None);
        };
        let s: Secret = self.ask(
            item.as_str(),
            "org.freedesktop.Secret.Item",
            "GetSecret",
            &(&self.session,),
        )?;
        Ok(String::from_utf8(s.2).ok().filter(|k| !k.is_empty()))
    }

    fn set(&self, name: &str, value: Option<&str>) -> Result<(), String> {
        let Some(value) = value else {
            for i in self.items(name)? {
                let prompt: OwnedObjectPath = self.ask(i.as_str(), "org.freedesktop.Secret.Item", "Delete", &())?;
                self.prompt(&prompt)?;
            }
            return Ok(());
        };
        let default: OwnedObjectPath = OwnedObjectPath::try_from(COLLECTION).map_err(e)?;
        self.unlock(&[default])?;
        let label = format!("DriVon {name}");
        let props = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Value::from(label)),
            ("org.freedesktop.Secret.Item.Attributes", Value::from(attributes(name))),
        ]);
        let secret = (&self.session, Vec::<u8>::new(), value.as_bytes(), "text/plain");
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = self.ask(
            COLLECTION,
            "org.freedesktop.Secret.Collection",
            "CreateItem",
            &(props, secret, true),
        )?;
        self.prompt(&prompt)
    }
}

pub struct Vault {
    store: Option<Store>,
    file: PathBuf,
    /// What was read, so a snapshot of the app asks only once.
    seen: Mutex<HashMap<String, Option<String>>>,
}

impl Vault {
    pub fn open(data: &Path) -> Vault {
        let file = data.join("keys.json");
        let store = match std::env::var_os("DRIVON_KEYS_IN_FILE") {
            Some(_) => None,
            None => Store::open()
                .map_err(|why| eprintln!("{why}; keys go into {}", file.display()))
                .ok(),
        };
        Vault {
            store,
            file,
            seen: Mutex::default(),
        }
    }

    /// The desktop has a password store, and DriVon uses it.
    pub fn is_store(&self) -> bool {
        self.store.is_some()
    }

    fn read_file(&self) -> HashMap<String, String> {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = seen.get(name) {
            return v.clone();
        }
        let stored = match self.store.as_ref().map(|s| s.get(name)) {
            Some(Ok(v)) => v,
            Some(Err(why)) => {
                eprintln!("{why}");
                None
            }
            None => None,
        };
        let v = stored.or_else(|| self.read_file().remove(name));
        seen.insert(name.into(), v.clone());
        v
    }

    pub fn set(&self, name: &str, value: Option<&str>) -> Result<(), String> {
        let mut file = self.read_file();
        let was = file.remove(name).is_some();
        match &self.store {
            Some(s) => {
                s.set(name, value)?;
                if was {
                    self.write(&file)?; // it moved to the store
                }
            }
            None => {
                if let Some(v) = value {
                    file.insert(name.into(), v.into());
                }
                self.write(&file)?;
            }
        }
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.into(), value.map(String::from));
        Ok(())
    }

    fn write(&self, keys: &HashMap<String, String>) -> Result<(), String> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let why = |e: std::io::Error| format!("The key could not be saved: {e}");
        let tmp = self.file.with_extension("new");
        let _ = std::fs::remove_file(&tmp);
        if let Some(d) = self.file.parent() {
            std::fs::create_dir_all(d).map_err(why)?;
        }
        // Readable by this user only, from the first byte.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(serde_json::to_string(keys).unwrap_or_default().as_bytes()))
            .and_then(|()| std::fs::rename(&tmp, &self.file))
            .map_err(why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(v: &dyn Fn() -> Vault) {
        v().set("DRIVON_TEST_KEY", Some("abc-123")).unwrap();
        assert_eq!(v().get("DRIVON_TEST_KEY").as_deref(), Some("abc-123"));
        v().set("DRIVON_TEST_KEY", Some("def")).unwrap();
        assert_eq!(v().get("DRIVON_TEST_KEY").as_deref(), Some("def"));
        v().set("DRIVON_TEST_KEY", None).unwrap();
        v().set("DRIVON_TEST_KEY", None).unwrap();
        assert_eq!(v().get("DRIVON_TEST_KEY"), None);
    }

    #[test]
    fn a_key_can_be_saved_read_and_deleted() {
        let dir = std::env::temp_dir().join(format!("drivon-vault-{}", std::process::id()));
        let file = || Vault {
            store: None,
            file: dir.join("keys.json"),
            seen: Mutex::default(),
        };
        round(&file);
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.join("keys.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "nobody else can read it");
        let _ = std::fs::remove_dir_all(&dir);
        match Store::open() {
            Ok(_) => round(&|| Vault::open(&dir)),
            Err(why) => eprintln!("skipped: {why}"),
        }
    }
}
