//! One DriVon at a time. A second start hands its wish to the first one, so
//! `drivon --live` works as a shortcut on desktops that keep their own.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

/// What a start asks of the DriVon that runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    Open,
    Live,
    Stop,
    Quit,
    /// Started with the desktop: nothing to show.
    Nothing,
}

const WORDS: [(&str, Wish); 4] = [
    ("--live", Wish::Live),
    ("--stop", Wish::Stop),
    ("--quit", Wish::Quit),
    ("--hidden", Wish::Nothing),
];

pub fn wish(args: impl Iterator<Item = String>) -> Wish {
    args.filter_map(|a| WORDS.iter().find(|w| w.0 == a).map(|w| w.1))
        .next()
        .unwrap_or(Wish::Open)
}

fn socket(data: &std::path::Path) -> PathBuf {
    // One for each data folder, in the folder only this user can enter.
    let mut id = DefaultHasher::new();
    data.hash(&mut id);
    let id = id.finish();
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| data.to_path_buf())
        .join(format!("drivon-{id:x}.sock"))
}

pub enum Start {
    /// This is the one that runs: what later starts ask comes through here.
    First(UnixListener),
    /// Another one runs and was told.
    Told,
}

pub fn claim(data: &std::path::Path, wish: Wish) -> Result<Start, String> {
    let path = socket(data);
    if let Ok(mut s) = UnixStream::connect(&path) {
        let word = WORDS.iter().find(|w| w.1 == wish).map_or("--open", |w| w.0);
        let _ = s.write_all(word.as_bytes());
        return Ok(Start::Told);
    }
    // Nobody answers: what is left of one that ended.
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::create_dir_all(data);
    UnixListener::bind(&path)
        .map(Start::First)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The next wish of another start.
pub fn next(l: &UnixListener) -> Option<Wish> {
    let (mut s, _) = l.accept().ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let mut b = [0u8; 16];
    let n = s.read(&mut b).unwrap_or(0);
    Some(wish(std::iter::once(String::from_utf8_lossy(&b[..n]).into_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_tells_the_first() {
        let dir = std::env::temp_dir().join(format!("drivon-instance-{}", std::process::id()));
        let Ok(Start::First(l)) = claim(&dir, Wish::Open) else {
            panic!("the first start is the one that runs");
        };
        for w in [Wish::Live, Wish::Open, Wish::Stop] {
            assert!(matches!(claim(&dir, w), Ok(Start::Told)));
            assert_eq!(next(&l), Some(w));
        }
        drop(l);
        assert!(
            matches!(claim(&dir, Wish::Open), Ok(Start::First(_))),
            "one that ended is replaced"
        );
        let _ = std::fs::remove_file(socket(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
