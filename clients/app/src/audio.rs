//! Sound as the brain wants it: 24 kHz mono, 16 bit, in pieces of 40 ms.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

pub const RATE: u32 = 24_000;
/// 40 ms.
pub const CHUNK: usize = 960;

/// Turns what a microphone gives into chunks.
pub struct Feed {
    channels: usize,
    step: f64,
    /// Where the next sample falls between the last two, 0 to 1 (or more).
    at: f64,
    last: f32,
    /// A one-pole low pass against aliasing, when the rate goes down.
    smooth: f32,
    low: [f32; 2],
    out: Vec<i16>,
}

impl Feed {
    pub fn new(rate: u32, channels: u16) -> Feed {
        let step = f64::from(rate) / f64::from(RATE);
        let cut = 10_000.0_f32;
        let smooth = if rate > RATE {
            1.0 - (-2.0 * std::f32::consts::PI * cut / rate as f32).exp()
        } else {
            1.0
        };
        Feed {
            channels: usize::from(channels).max(1),
            step,
            at: 0.0,
            last: 0.0,
            smooth,
            low: [0.0; 2],
            out: vec![],
        }
    }

    /// Interleaved samples in, whole chunks out with their loudness (0 to 1).
    pub fn push(&mut self, samples: &[f32]) -> Vec<(Vec<u8>, f32)> {
        for frame in samples.chunks_exact(self.channels) {
            let mut s = frame.iter().sum::<f32>() / self.channels as f32;
            for l in &mut self.low {
                *l += self.smooth * (s - *l);
                s = *l;
            }
            while self.at < 1.0 {
                let v = self.last + (s - self.last) * self.at as f32;
                self.out.push((v.clamp(-1.0, 1.0) * 32767.0) as i16);
                self.at += self.step;
            }
            self.at -= 1.0;
            self.last = s;
        }
        let mut chunks = vec![];
        while self.out.len() >= CHUNK {
            let c: Vec<i16> = self.out.drain(..CHUNK).collect();
            chunks.push((c.iter().flat_map(|s| s.to_le_bytes()).collect(), level(&c)));
        }
        chunks
    }
}

/// What an open microphone sends: interleaved samples, or why it ended.
/// A gap in the sound is neither: the stream goes on after it.
pub type Sound = Result<Vec<f32>, String>;

/// Pauses before each attempt to open a microphone that ended.
const AGAIN: [Duration; 5] = [
    Duration::from_millis(50),
    Duration::from_millis(250),
    Duration::from_millis(750),
    Duration::from_millis(1500),
    Duration::from_millis(3000),
];
/// Sound for this long, and the next loss gets every attempt again.
const STEADY: Duration = Duration::from_secs(10);

/// Pass chunks on until `end`. A microphone that ends (another one became the
/// default, a headset slept) is opened again; only when that keeps failing is
/// the loss passed on. `open` gives the stream, which lives as long as it is
/// used, with its format and its sound.
pub fn listen<S>(
    first: (S, Feed, Receiver<Sound>),
    mut open: impl FnMut() -> Result<(S, Feed, Receiver<Sound>), String>,
    end: &AtomicBool,
    mut to: impl FnMut(Result<(Vec<u8>, f32), String>),
) {
    let mut now = Some(first);
    let mut tries = 0;
    let mut since = Instant::now();
    let mut why = String::new();
    while !end.load(Ordering::SeqCst) {
        let Some((_, feed, sound)) = &mut now else {
            let Some(pause) = AGAIN.get(tries) else {
                to(Err(format!("The microphone stopped: {why}")));
                return;
            };
            tries += 1;
            std::thread::sleep(*pause);
            if end.load(Ordering::SeqCst) {
                return;
            }
            match open() {
                Ok(s) => {
                    now = Some(s);
                    since = Instant::now();
                }
                Err(e) => why = e,
            }
            continue;
        };
        match sound.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(samples)) => {
                if since.elapsed() > STEADY {
                    tries = 0;
                }
                for c in feed.push(&samples) {
                    to(Ok(c));
                }
            }
            Ok(Err(e)) => {
                eprintln!("microphone: {e} Opening it again.");
                why = e;
                now = None;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                why = "it was closed.".into();
                now = None;
            }
        }
    }
}

/// How loud it looks on the companion: 0 for a quiet room, 1 for a loud voice.
fn level(c: &[i16]) -> f32 {
    let mean = c.iter().map(|s| (f32::from(*s) / 32768.0).powi(2)).sum::<f32>() / c.len() as f32;
    let db = 10.0 * mean.max(1e-9).log10();
    ((db + 50.0) / 35.0).clamp(0.0, 1.0)
}

/// The agent's voice (24 kHz mono) at the rate the speakers run at.
pub fn for_speakers(pcm: &[u8], rate: u32) -> Vec<f32> {
    let s: Vec<f32> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
    if s.is_empty() {
        return vec![];
    }
    let step = f64::from(RATE) / f64::from(rate);
    let n = (s.len() as f64 / step) as usize;
    (0..n)
        .map(|i| {
            let at = i as f64 * step;
            let k = at as usize;
            let (a, b) = (s[k.min(s.len() - 1)], s[(k + 1).min(s.len() - 1)]);
            a + (b - a) * at.fract() as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    /// A microphone that gives 40 ms of sound and then ends.
    fn short(n: u32) -> (u32, Feed, Receiver<Sound>) {
        let (tx, rx) = channel();
        tx.send(Ok(vec![0.1; CHUNK])).unwrap();
        tx.send(Err(format!("lost {n}."))).unwrap();
        (n, Feed::new(RATE, 1), rx)
    }

    #[test]
    fn a_microphone_that_ends_is_opened_again() {
        let end = AtomicBool::new(false);
        let (mut opened, mut heard) = (0, 0);
        let open = || {
            opened += 1;
            Ok(short(opened))
        };
        listen(short(0), open, &end, |c| {
            c.expect("a loss that was mended is not passed on");
            heard += 1;
            if heard == 3 {
                end.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!((opened, heard), (2, 3));
    }

    #[test]
    fn a_microphone_that_is_gone_says_so_once() {
        let mut got = vec![];
        let gone = || Err::<(u32, Feed, Receiver<Sound>), _>("No microphone was found.".to_string());
        listen(short(0), gone, &AtomicBool::new(false), |c| got.push(c.map(|_| ())));
        assert_eq!(
            got,
            [
                Ok(()),
                Err("The microphone stopped: No microphone was found.".to_string())
            ]
        );
    }

    fn tone(hz: f32, rate: u32, channels: usize, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .flat_map(|i| {
                let v = (i as f32 * hz * std::f32::consts::TAU / rate as f32).sin() * 0.5;
                std::iter::repeat_n(v, channels)
            })
            .collect()
    }

    #[test]
    fn keeps_time_and_pitch_from_any_microphone() {
        for (rate, ch) in [(48_000, 2), (44_100, 1), (16_000, 1), (24_000, 1)] {
            let mut f = Feed::new(rate, ch);
            let mut pcm = vec![];
            for part in tone(440.0, rate, ch.into(), 1.0).chunks(1024 * usize::from(ch)) {
                for (c, l) in f.push(part) {
                    assert_eq!(c.len(), CHUNK * 2);
                    assert!((0.0..=1.0).contains(&l));
                    pcm.extend(c);
                }
            }
            let s: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
            assert!((s.len() as i64 - 24_000).abs() <= CHUNK as i64, "{rate}: {}", s.len());
            let ups = s.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count() as f64 / (s.len() as f64 / 24_000.0);
            assert!((ups - 440.0).abs() < 4.0, "{rate}: {ups} Hz");
        }
    }

    #[test]
    fn a_quiet_room_is_quiet() {
        let mut f = Feed::new(24_000, 1);
        assert_eq!(f.push(&vec![0.0; 960])[0].1, 0.0);
        assert!(f.push(&tone(300.0, 24_000, 1, 0.04))[0].1 > 0.7);
    }

    #[test]
    fn the_voice_fits_the_speakers() {
        let pcm: Vec<u8> = (0..2400i16).flat_map(|i| i.to_le_bytes()).collect();
        assert_eq!(for_speakers(&pcm, 48_000).len(), 4800);
        assert!(for_speakers(&[], 48_000).is_empty());
    }
}
