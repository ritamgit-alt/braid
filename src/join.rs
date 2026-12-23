//! How the copies' changes get to the program they came from.
//!
//! The parent opens a gate before the fork, so every copy knows where it is and its token. After
//! the fork each copy sends one report and waits until the parent has it. The parent keeps the
//! reports until all are there. A copy that dies while it sends has not reported.
//!
//! A lost copy can be made again from where it began. The first one may still be alive, only out of reach for a
//! while, and what it did is done once more by others. So every report says which life of its copy it is from,
//! and the parent takes none but the latest's.

use crate::patch::Patch;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub type Token = [u8; 16];

const MAGIC: &[u8; 4] = b"BRJ2";
const HEAD: usize = 37;
const GOT_IT: u8 = b'K';
const NOT_WANTED: u8 = b'X';
const DONE: u8 = 0;
const FAILED: u8 = 1;
/// How long either side waits for the other to send or take anything at all.
const SILENCE: Duration = Duration::from_secs(30);
/// A parent that runs but has not listened for this long is gone, or has given up its fork.
const CLOSED: Duration = Duration::from_secs(2);
/// The most of a failed copy's message that is kept.
const MESSAGE: u64 = 64 << 10;

/// What a copy has to say at its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Done(Patch),
    /// The copy's program failed, with this message.
    Failed(String),
}

pub struct Gate {
    listener: TcpListener,
    token: Token,
}

impl Gate {
    pub fn open(address: impl ToSocketAddrs) -> io::Result<Gate> {
        let mut token = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut token)?;
        Ok(Gate { listener: TcpListener::bind(address)?, token })
    }

    pub fn port(&self) -> io::Result<u16> {
        self.listener.local_addr().map(|address| address.port())
    }

    pub fn token(&self) -> Token {
        self.token
    }

    /// Starts to take reports from copies 1 to `copies - 1`, of at most `most` bytes each.
    pub fn receive(self, copies: u32, most: u64) -> io::Result<Waiting> {
        // Taking turns between a waiting accept and a look at `stop`.
        self.listener.set_nonblocking(true)?;
        let shared = Arc::new(Shared {
            reports: Mutex::new((1..copies).map(|_| None).collect()),
            lives: Mutex::new(vec![0; copies.saturating_sub(1) as usize]),
            came: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let (gate, inside) = (self, shared.clone());
        let door = thread::spawn(move || {
            while !inside.stop.load(Ordering::Relaxed) {
                match gate.listener.accept() {
                    Ok((stream, _)) => {
                        let (token, inside) = (gate.token, inside.clone());
                        // One thread for each, so a copy that hangs holds up no other. What goes
                        // wrong here is that copy's: it tries again, or is found missing.
                        thread::spawn(move || take(stream, token, most, &inside));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(1)),
                }
            }
        });
        Ok(Waiting { shared, door: Some(door) })
    }
}

struct Shared {
    /// By number, from copy 1.
    reports: Mutex<Vec<Option<Report>>>,
    /// How often each was made again. It changes only while `reports` is locked too.
    lives: Mutex<Vec<u32>>,
    came: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn reports(&self) -> MutexGuard<'_, Vec<Option<Report>>> {
        self.reports.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lives(&self) -> MutexGuard<'_, Vec<u32>> {
        self.lives.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn take(mut stream: TcpStream, token: Token, most: u64, shared: &Shared) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(SILENCE))?;
    stream.set_write_timeout(Some(SILENCE))?;
    let mut head = [0; HEAD];
    stream.read_exact(&mut head)?;
    let copy = u32::from_le_bytes(head[20..24].try_into().unwrap());
    let len = u64::from_le_bytes(head[25..33].try_into().unwrap());
    let life = u32::from_le_bytes(head[33..].try_into().unwrap());
    let known = (1..=shared.reports().len()).contains(&(copy as usize));
    let most = if head[24] == FAILED { MESSAGE } else { most };
    if &head[..4] != MAGIC || head[4..20] != token || !known || len > most {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut body = Vec::new();
    (&mut stream).take(len).read_to_end(&mut body)?;
    if body.len() as u64 != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let report = match head[24] {
        DONE => Patch::decode(&body).filter(|patch| patch.copy == copy).map(Report::Done),
        FAILED => Some(Report::Failed(String::from_utf8_lossy(&body).into_owned())),
        _ => None,
    };
    let report = report.ok_or(io::ErrorKind::InvalidData)?;
    let wanted = {
        let mut reports = shared.reports();
        // The parent may have stopped waiting.
        let place = reports.get_mut(copy as usize - 1).ok_or(io::ErrorKind::ConnectionAborted)?;
        let wanted = shared.lives()[copy as usize - 1] == life;
        if wanted {
            // A copy that did not hear the answer sends its report again. The first one stands.
            place.get_or_insert(report);
        }
        wanted
    };
    shared.came.notify_all();
    stream.write_all(&[if wanted { GOT_IT } else { NOT_WANTED }])
}

/// The parent's side after the fork.
pub struct Waiting {
    shared: Arc<Shared>,
    door: Option<JoinHandle<()>>,
}

impl Waiting {
    /// Waits for at most `long`, and returns the copies still to wait for. Those are none once every
    /// report is there, and none once a copy says it failed, for then nothing will be merged.
    pub fn wait(&self, long: Duration) -> Vec<u32> {
        let until = Instant::now() + long;
        let mut reports = self.shared.reports();
        loop {
            if reports.iter().any(|report| matches!(report, Some(Report::Failed(_)))) {
                return Vec::new();
            }
            let still: Vec<u32> =
                (1..).zip(&*reports).filter(|(_, report)| report.is_none()).map(|(copy, _)| copy).collect();
            let left = until.saturating_duration_since(Instant::now());
            if still.is_empty() || left.is_zero() {
                return still;
            }
            reports = match self.shared.came.wait_timeout(reports, left) {
                Ok((reports, _)) => reports,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    /// Whether a copy has said that it failed.
    pub fn failed(&self) -> bool {
        self.shared.reports().iter().any(|report| matches!(report, Some(Report::Failed(_))))
    }

    /// From now on only the next life of this copy can report, whose number this returns. There is none if the
    /// copy has reported after all: then it is not lost.
    pub fn again(&self, copy: u32) -> Option<u32> {
        let reports = self.shared.reports();
        if reports.get(copy.checked_sub(1)? as usize)?.is_some() {
            return None;
        }
        let life = &mut self.shared.lives()[copy as usize - 1];
        *life += 1;
        Some(*life)
    }

    /// Closes the gate and gives the reports, from copy 1 on.
    pub fn finish(self) -> Vec<Option<Report>> {
        std::mem::take(&mut *self.shared.reports())
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(door) = self.door.take() {
            let _ = door.join();
        }
    }
}

/// Sends the report of a copy in one of its lives, and returns once the parent has it. It tries until `long` is
/// over, or until it is clear that nobody listens there any more or wants the report.
pub fn send(
    to: impl ToSocketAddrs, token: Token, copy: u32, life: u32, report: &Report, long: Duration,
) -> io::Result<()> {
    let (kind, body) = match report {
        Report::Done(patch) => (DONE, patch.encode()),
        Report::Failed(message) => {
            let mut end = message.len().min(MESSAGE as usize);
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            (FAILED, message.as_bytes()[..end].to_vec())
        }
    };
    let mut head = Vec::with_capacity(HEAD);
    head.extend_from_slice(MAGIC);
    head.extend_from_slice(&token);
    head.extend_from_slice(&copy.to_le_bytes());
    head.push(kind);
    head.extend_from_slice(&(body.len() as u64).to_le_bytes());
    head.extend_from_slice(&life.to_le_bytes());
    let until = Instant::now() + long;
    let mut pause = Duration::from_millis(5);
    let mut refused = None;
    loop {
        let done = attempt(&to, &head, &body);
        match &done {
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                refused.get_or_insert_with(Instant::now);
            }
            _ => refused = None,
        }
        let closed = refused.is_some_and(|since| since.elapsed() >= CLOSED);
        match done {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Err(error),
            Err(_) if !closed && Instant::now() + pause < until => {
                thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_secs(1));
            }
            done => return done,
        }
    }
}

fn attempt(to: &impl ToSocketAddrs, head: &[u8], body: &[u8]) -> io::Result<()> {
    let address = to.to_socket_addrs()?.next().ok_or(io::ErrorKind::InvalidInput)?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(SILENCE))?;
    stream.set_write_timeout(Some(SILENCE))?;
    stream.write_all(head)?;
    stream.write_all(body)?;
    let mut answer = [0];
    stream.read_exact(&mut answer)?;
    match answer[0] {
        GOT_IT => Ok(()),
        NOT_WANTED => {
            let why = "this copy was given up as lost, and another one does its work";
            Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
        }
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}
