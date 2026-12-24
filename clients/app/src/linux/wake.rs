//! A thread that waits for the X server and for other threads at once.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

/// Wakes the thread that has the [`Sleeper`].
#[derive(Clone)]
pub struct Wake(Arc<UnixStream>);

impl Wake {
    pub fn set(&self) {
        // Full means it is about to wake up anyway.
        let _ = (&*self.0).write(&[1]);
    }
}

pub struct Sleeper(UnixStream);

pub fn pair() -> std::io::Result<(Wake, Sleeper)> {
    let (a, b) = UnixStream::pair()?;
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    Ok((Wake(Arc::new(a)), Sleeper(b)))
}

impl Sleeper {
    /// Until `other` has something to read, someone calls [`Wake::set`], or
    /// the time is over. True: it was `set`.
    pub fn wait(&mut self, other: RawFd, most: Option<Duration>) -> bool {
        let look = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [look(self.0.as_raw_fd()), look(other)];
        let ms = most.map_or(-1, |d| i32::try_from(d.as_millis()).unwrap_or(i32::MAX));
        // SAFETY: two live descriptors in an array of two.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        if fds[1].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            std::thread::sleep(Duration::from_millis(50)); // the screen went away
        }
        let mut buf = [0u8; 64];
        let mut woken = false;
        while matches!(self.0.read(&mut buf), Ok(n) if n > 0) {
            woken = true;
        }
        woken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sleeper_wakes_when_called_and_when_time_is_up() {
        let (w, mut s) = pair().unwrap();
        let (_keep, quiet) = pair().unwrap();
        let other = quiet.0.as_raw_fd();
        assert!(!s.wait(other, Some(Duration::from_millis(5))));
        w.set();
        w.set();
        assert!(s.wait(other, None));
        assert!(!s.wait(other, Some(Duration::ZERO)), "both calls were one wake");
    }
}
