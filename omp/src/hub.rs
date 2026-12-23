//! What the program and its copies say to each other.
//!
//! Each copy has one link to the program for as long as it lives, and a link that ends is a copy that is lost. One
//! thread of the program serves them all. It is made once and stays, as a thread that came and went would leave
//! its stack behind in the C library's lists, among the memory that is merged.
//!
//! A copy asks for pieces of the loop until none is left. Then it asks for its turn: what comes after a loop, like
//! adding a partial sum to the total, is done by one copy at a time, each on top of what the others did there. At
//! last it hands in what it changed in the loop, and apart from that what it changed in its turn.

use crate::sys::*;
use braid::Patch;
use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const HELLO: u8 = 1;
const TAKE: u8 = 2;
const TURN: u8 = 3;
const DONE: u8 = 4;
const FAILED: u8 = 5;
pub type Token = [u8; 16];
/// From one number to before another.
pub type Piece = (u64, u64);

/// What a copy hands in at its end.
pub struct Done {
    /// What it changed in the loop, and what in its turn.
    pub patches: [Patch; 2],
    /// Its new memory: from where on, and what is in it.
    pub heap: (usize, Vec<u8>),
    /// What it wanted to free of the program's.
    pub freed: Vec<usize>,
    /// What it printed, and what it wrote to standard error.
    pub said: [Vec<u8>; 2],
}

#[derive(Default)]
pub struct Board {
    copies: u32,
    count: u64,
    next: u64,
    least: u64,
    /// What lost copies had. The program gets none of it, as that may be what they were lost by.
    back: Vec<Piece>,
    took: Vec<Vec<Piece>>,
    lives: Vec<u32>,
    pub done: Vec<Option<Done>>,
    /// The copies whose links have ended, and in which life.
    pub gone: Vec<(u32, u32)>,
    pub failed: Option<String>,
    /// What was changed in the turns so far, in order.
    ends: Vec<Vec<u8>>,
    turn: Option<u32>,
    token: Token,
    most: u64,
}

impl Board {
    pub fn new(copies: u32, count: u64, least: u64, token: Token, most: u64) -> Board {
        let all = || 0..copies;
        Board {
            copies, count, least, token, most,
            took: all().map(|_| Vec::new()).collect(),
            lives: vec![0; copies as usize],
            done: all().map(|_| None).collect(),
            ..Board::default()
        }
    }

    /// The next piece for this one. The pieces get smaller towards the end, so that all are done at about the
    /// same time.
    pub fn take(&mut self, number: u32) -> Option<Piece> {
        let back = if number > 0 { self.back.pop() } else { None };
        let piece = if let Some((start, end)) = back {
            let stop = end.min(start + self.least.max((end - start) / 2));
            if stop < end {
                self.back.push((stop, end));
            }
            (start, stop)
        } else {
            let left = self.count - self.next;
            let start = self.next;
            self.next += left.min(self.least.max(left / (2 * u64::from(self.copies))));
            (start, self.next)
        };
        self.took[number as usize].push(piece);
        (piece.0 < piece.1).then_some(piece)
    }

    /// From now on only the next life of this copy counts, whose number this returns.
    pub fn again(&mut self, number: u32) -> u32 {
        let life = &mut self.lives[number as usize];
        *life += 1;
        self.back.extend(self.took[number as usize].drain(..).filter(|piece| piece.0 < piece.1));
        *life
    }

    pub fn life(&self, number: u32) -> u32 {
        self.lives[number as usize]
    }

    /// What was changed in the turns, in the order they had. Only the copies' last lives are among them.
    pub fn turns(&self) -> Vec<Patch> {
        self.ends.iter().filter_map(|end| Patch::decode(end)).collect()
    }

    /// The copies that have not handed in what they did.
    pub fn missing(&self) -> Vec<u32> {
        (1..self.copies).filter(|number| self.done[*number as usize].is_none()).collect()
    }
}

/// Says that the program still wants its fork.
pub type Here = Box<dyn Fn() + Send>;

enum Order {
    Open(TcpListener, Option<Here>),
    Close,
}

pub struct Hub {
    board: Mutex<Board>,
    news: Condvar,
    order: Mutex<Option<Order>>,
    wake: UnixStream,
}

static HUB: OnceLock<Hub> = OnceLock::new();

/// Starts the thread, if it does not run yet. That has to be before the memory is looked at.
pub fn hub() -> &'static Hub {
    HUB.get_or_init(|| {
        let (wake, woken) = UnixStream::pair().expect("no pair of sockets");
        std::thread::Builder::new().name("braid".into()).spawn(move || serve(woken)).expect("no thread");
        Hub { board: Mutex::default(), news: Condvar::new(), order: Mutex::new(None), wake }
    })
}

impl Hub {
    pub fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Waits for something new on the board, but not for long.
    pub fn wait<'a>(&self, board: MutexGuard<'a, Board>) -> MutexGuard<'a, Board> {
        match self.news.wait_timeout(board, Duration::from_millis(50)) {
            Ok((board, _)) => board,
            Err(poisoned) => poisoned.into_inner().0,
        }
    }

    fn tell(&self, order: Order) {
        let mut place = self.order.lock().unwrap();
        *place = Some(order);
        (&self.wake).write_all(&[0]).expect("the thread that serves the copies is gone");
        while place.is_some() {
            place = self.news.wait_timeout(place, Duration::from_millis(50)).unwrap().0;
        }
    }

    /// From now on the copies are heard, and `here` is called now and then.
    pub fn open(&self, board: Board, listener: TcpListener, here: Option<Here>) {
        *self.board() = board;
        self.tell(Order::Open(listener, here));
    }

    pub fn close(&self) {
        self.tell(Order::Close);
    }
}

struct Link {
    stream: TcpStream,
    who: Option<(u32, u32)>,
    input: Vec<u8>,
    output: Vec<u8>,
    waits: bool,
}

fn serve(woken: UnixStream) {
    let hub = loop {
        match HUB.get() {
            Some(hub) => break hub,
            None => std::thread::yield_now(),
        }
    };
    let (mut listener, mut here): (Option<TcpListener>, Option<Here>) = (None, None);
    let mut links: Vec<Link> = Vec::new();
    let mut queue: VecDeque<u32> = VecDeque::new();
    let minute = Duration::from_secs(60);
    let mut word = Instant::now() + minute;
    loop {
        let look = |file: c_int, events| Poll { file, events, found: 0 };
        // The kernel leaves out what is -1.
        let door = listener.as_ref().map_or(-1, |it| it.as_raw_fd());
        let mut files = vec![look(woken.as_raw_fd(), POLLIN), look(door, POLLIN)];
        files.extend(links.iter().map(|link| {
            look(link.stream.as_raw_fd(), if link.output.is_empty() { POLLIN } else { POLLIN | POLLOUT })
        }));
        let left = word.saturating_duration_since(Instant::now()).as_millis() as c_int;
        unsafe { poll(files.as_mut_ptr(), files.len() as _, if here.is_some() { left } else { -1 }) };
        if let (Some(here), true) = (&here, Instant::now() >= word) {
            here();
            word = Instant::now() + minute;
        }
        if files[0].found != 0 {
            let _ = (&woken).read(&mut [0; 8]);
            match hub.order.lock().unwrap().take() {
                Some(Order::Open(new, word)) => (listener, here) = (Some(new), word),
                Some(Order::Close) => (listener, here) = (None, None),
                None => {}
            }
            links.clear();
            queue.clear();
            hub.news.notify_all();
            continue;
        }
        let mut board = hub.board();
        let mut at = 0;
        links.retain_mut(|link| {
            let found = files[2 + at].found;
            at += 1;
            if found == 0 || link.step(&mut board, &mut queue).is_ok() {
                return true;
            }
            if let Some((number, life)) = link.who {
                queue.retain(|it| *it != number);
                if board.turn == Some(number) {
                    board.turn = None;
                }
                if board.life(number) == life && board.done[number as usize].is_none() {
                    board.gone.push((number, life));
                }
            }
            false
        });
        while board.turn.is_none() {
            let Some(number) = queue.pop_front() else { break };
            let who = Some((number, board.life(number)));
            if let Some(link) = links.iter_mut().find(|link| link.waits && link.who == who) {
                link.waits = false;
                board.turn = Some(number);
                link.answer(&board.ends.iter().map(Vec::as_slice).collect::<Vec<_>>());
            }
        }
        if files[1].found != 0 {
            while let Some(Ok((stream, _))) = listener.as_ref().map(TcpListener::accept) {
                if stream.set_nonblocking(true).is_ok() && ask_for_life(&stream) {
                    links.push(Link { stream, who: None, input: Vec::new(), output: Vec::new(), waits: false });
                }
            }
        }
        hub.news.notify_all();
    }
}

impl Link {
    /// Reads and writes what it can without waiting.
    fn step(&mut self, board: &mut Board, queue: &mut VecDeque<u32>) -> io::Result<()> {
        /// So that a long report holds up nobody.
        const AT_ONCE: usize = 4 << 20;
        self.write()?;
        let mut left = AT_ONCE;
        loop {
            let want = match self.input.get(..8) {
                None => 8,
                Some(head) => {
                    let len = u64::from_le_bytes(head.try_into().unwrap());
                    let most = if self.who.is_none() { 64 } else { board.most };
                    if len == 0 || len > most {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    8 + len as usize
                }
            };
            let need = want - self.input.len();
            if need == 0 {
                let message = std::mem::take(&mut self.input);
                self.hear(&message[8..], board, queue).ok_or(io::ErrorKind::InvalidData)?;
                self.write()?;
                continue;
            }
            if left == 0 {
                return Ok(());
            }
            // As much as there is, up to what is needed. What was read stays also when the rest has to wait.
            let before = self.input.len();
            let read = (&mut self.stream).take(need.min(left) as u64).read_to_end(&mut self.input);
            left -= self.input.len() - before;
            match read {
                Ok(_) if self.input.len() == before => return Err(io::ErrorKind::UnexpectedEof.into()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error),
                Ok(_) => {}
            }
        }
    }

    fn write(&mut self) -> io::Result<()> {
        while !self.output.is_empty() {
            match self.stream.write(&self.output) {
                Ok(len) => drop(self.output.drain(..len)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn answer(&mut self, parts: &[&[u8]]) {
        self.output.extend(frame(parts));
        // What goes wrong here shows again at the next step.
        let _ = self.write();
    }

    /// None if it makes no sense, or comes from a copy that was given up.
    fn hear(&mut self, message: &[u8], board: &mut Board, queue: &mut VecDeque<u32>) -> Option<()> {
        let (kind, rest) = message.split_first()?;
        if *kind == HELLO {
            let (token, who) = rest.split_at(16.min(rest.len()));
            let number = u32::from_le_bytes(who.get(..4)?.try_into().ok()?);
            let life = u32::from_le_bytes(who.get(4..)?.try_into().ok()?);
            let good = token == board.token && (1..board.copies).contains(&number) && board.life(number) == life;
            self.who = good.then_some((number, life));
            return good.then_some(());
        }
        let (number, life) = self.who?;
        if board.life(number) != life {
            return None;
        }
        match *kind {
            TAKE => {
                let (start, stop) = board.take(number).unwrap_or((0, 0));
                self.answer(&[&start.to_le_bytes(), &stop.to_le_bytes()]);
            }
            TURN => {
                self.waits = true;
                queue.push_back(number);
            }
            DONE => {
                let parts = parts(rest)?;
                let end = parts.get(1)?.to_vec();
                let done = Done::read(&parts, number)?;
                if board.turn == Some(number) {
                    board.turn = None;
                    if done.patches[1].changed() > 0 {
                        board.ends.push(end);
                    }
                }
                board.done[number as usize] = Some(done);
                self.answer(&[b"thanks"]);
            }
            FAILED => {
                let why = String::from_utf8_lossy(rest).into_owned();
                board.failed.get_or_insert(why);
            }
            _ => return None,
        }
        Some(())
    }
}

/// The length of the whole, and each part with its own.
fn frame(all: &[&[u8]]) -> Vec<u8> {
    let len = all.iter().map(|part| 8 + part.len()).sum::<usize>();
    let mut out = Vec::with_capacity(8 + len + 1);
    out.extend_from_slice(&(len as u64 + 1).to_le_bytes());
    out.push(0);
    for part in all {
        out.extend_from_slice(&(part.len() as u64).to_le_bytes());
        out.extend_from_slice(part);
    }
    out
}

fn parts(mut rest: &[u8]) -> Option<Vec<&[u8]>> {
    let mut all = Vec::new();
    while !rest.is_empty() {
        let len = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?) as usize;
        all.push(rest[8..].get(..len)?);
        rest = &rest[8 + len..];
    }
    Some(all)
}

impl Done {
    fn read(parts: &[&[u8]], number: u32) -> Option<Done> {
        let [changed, end, start, heap, freed, said, wrong] = *parts else { return None };
        let patch = |bytes| Patch::decode(bytes).filter(|patch| patch.copy == number);
        let numbers = |bytes: &[u8]| -> Vec<usize> {
            bytes.chunks_exact(8).map(|it| u64::from_le_bytes(it.try_into().unwrap()) as usize).collect()
        };
        Some(Done {
            patches: [patch(changed)?, patch(end)?],
            heap: (*numbers(start).first()?, heap.to_vec()),
            freed: numbers(freed),
            said: [said.to_vec(), wrong.to_vec()],
        })
    }
}

/// A copy's side.
pub struct Rope(TcpStream);

impl Rope {
    pub fn new(host: &str, port: u16, token: &Token, number: u32, life: u32) -> io::Result<Rope> {
        let until = Instant::now() + Duration::from_secs(30);
        let stream = loop {
            match TcpStream::connect((host, port)) {
                Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
                stream => break stream?,
            }
        };
        ask_for_life(&stream);
        let mut rope = Rope(stream);
        rope.say(HELLO, &[token, &number.to_le_bytes()[..], &life.to_le_bytes()[..]].concat())?;
        Ok(rope)
    }

    fn say(&mut self, kind: u8, body: &[u8]) -> io::Result<()> {
        let mut head = (body.len() as u64 + 1).to_le_bytes().to_vec();
        head.push(kind);
        if body.len() < 4096 {
            head.extend_from_slice(body);
            return self.0.write_all(&head);
        }
        self.0.write_all(&head)?;
        self.0.write_all(body)
    }

    fn hear(&mut self) -> io::Result<Vec<Vec<u8>>> {
        let mut len = [0; 8];
        self.0.read_exact(&mut len)?;
        let mut body = Vec::new();
        let len = u64::from_le_bytes(len);
        (&mut self.0).take(len).read_to_end(&mut body)?;
        let whole = body.len() as u64 == len;
        let all = body.get(1..).filter(|_| whole).and_then(parts).ok_or(io::ErrorKind::UnexpectedEof)?;
        Ok(all.into_iter().map(<[u8]>::to_vec).collect())
    }

    pub fn take(&mut self) -> io::Result<Option<Piece>> {
        self.say(TAKE, &[])?;
        let answer = self.hear()?;
        let number = |at: usize| answer.get(at).and_then(|it| it[..].try_into().ok()).map(u64::from_le_bytes);
        let piece = number(0).zip(number(1)).ok_or(io::ErrorKind::InvalidData)?;
        Ok((piece.0 < piece.1).then_some(piece))
    }

    /// Waits until it is this copy's turn, and returns what the others did in theirs.
    pub fn turn(&mut self) -> io::Result<Vec<Patch>> {
        self.say(TURN, &[])?;
        let all = self.hear()?;
        all.iter().map(|it| Patch::decode(it).ok_or_else(|| io::ErrorKind::InvalidData.into())).collect()
    }

    pub fn done(&mut self, done: &Done) -> io::Result<()> {
        let bytes = |all: &[usize]| all.iter().flat_map(|it| (*it as u64).to_le_bytes()).collect::<Vec<u8>>();
        let [changed, end] = [0, 1].map(|which: usize| done.patches[which].encode());
        let (start, freed) = (bytes(&[done.heap.0]), bytes(&done.freed));
        let all = frame(&[&changed, &end, &start, &done.heap.1, &freed, &done.said[0], &done.said[1]]);
        self.say(DONE, &all[9..])?;
        self.hear().map(drop)
    }

    pub fn failed(&mut self, why: &str) {
        // Heard or not, this copy ends.
        let _ = self.say(FAILED, why.as_bytes());
    }
}

/// A side whose system is silent for 20 seconds is gone.
fn ask_for_life(stream: &TcpStream) -> bool {
    const TCP: c_int = 6;
    let set = |level, name, value: c_int| {
        let at = std::ptr::addr_of!(value).cast::<c_void>();
        unsafe { setsockopt(stream.as_raw_fd(), level, name, at, 4) == 0 }
    };
    let (keep_alive, first, every, times, unanswered) = ((1, 9), (TCP, 4), (TCP, 5), (TCP, 6), (TCP, 18));
    stream.set_nodelay(true).is_ok()
        && [(keep_alive, 1), (first, 5), (every, 3), (times, 5), (unanswered, 20_000)]
            .into_iter()
            .all(|((level, name), value)| set(level, name, value))
}
