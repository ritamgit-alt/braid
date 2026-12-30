//! Where the copies are made: virtax machines forked from this one, or processes on this computer for tests.
//!
//! The first is `python/braid/machines.py` once more. What there is to know about being frozen in the middle of a
//! question is written there.

use crate::sys::{_exit, fork, kill, setsid, waitpid, NOHANG, SIGKILL};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::{Duration, Instant};

const PORT: u16 = 7077;
/// How long the machine and its copies may take to go on.
const PATIENCE: Duration = Duration::from_secs(60);
/// How long the service may be away when a fork is asked for.
const AT_FIRST: Duration = Duration::from_secs(10);
/// How often the service is asked which copies are gone.
const LOOK: Duration = Duration::from_millis(250);

pub enum Home {
    Processes(HashMap<u32, i32>),
    Machines(Machines),
}

/// Which one this is after a fork: its number, how often it was lost before, and where the program is.
pub struct Who {
    pub number: u32,
    pub life: u32,
    pub host: String,
}

impl Home {
    pub fn new() -> Result<Home, String> {
        match std::env::var("BRAID_COPIES").as_deref() {
            Ok("processes") => Ok(Home::Processes(HashMap::new())),
            Ok("machines") | Err(_) => Machines::new().map(Home::Machines),
            Ok(other) => Err(format!("BRAID_COPIES is {other}, and can be machines or processes")),
        }
    }

    pub fn listens(&self) -> &'static str {
        match self {
            Home::Processes(_) => "127.0.0.1",
            Home::Machines(_) => "0.0.0.0",
        }
    }

    pub fn fork(&mut self, copies: u32) -> Result<Who, String> {
        match self {
            Home::Machines(it) => it.fork(copies),
            Home::Processes(all) => {
                for number in 1..copies {
                    match unsafe { fork() } {
                        0 => return Ok(Who { number, life: 0, host: "127.0.0.1".into() }),
                        -1 => return Err(format!("no new process: {}", io::Error::last_os_error())),
                        process => all.insert(number, process),
                    };
                }
                Ok(Who { number: 0, life: 0, host: String::new() })
            }
        }
    }

    /// Whether it did not answer when it was asked last.
    pub fn is_away(&self) -> bool {
        matches!(self, Home::Machines(it) if it.away.is_some())
    }

    /// The copies that are no more.
    pub fn ended(&mut self) -> Result<HashSet<u32>, String> {
        match self {
            Home::Machines(it) => it.ended(),
            Home::Processes(all) => {
                all.retain(|_, process| unsafe { waitpid(*process, null_mut(), NOHANG) } == 0);
                Ok(HashSet::new())
            }
        }
    }

    /// Makes a lost copy again. False where that is not possible.
    pub fn again(&mut self, number: u32, life: u32) -> bool {
        match self {
            Home::Machines(it) => {
                it.wanted.insert(number, life);
                it.ended.remove(&number);
                it.looked = None;
                true
            }
            Home::Processes(_) => false,
        }
    }

    /// The last thing a copy does.
    pub fn leave(&mut self) {
        if let Home::Machines(it) = self {
            let _ = it.insist("done", "", PATIENCE);
        }
    }

    /// Ends the copies, which are all done if it went `well`.
    pub fn stop(&mut self, well: bool) {
        match self {
            Home::Machines(it) => it.stop(well),
            Home::Processes(all) => {
                for (_, process) in all.drain() {
                    unsafe {
                        if !well {
                            kill(process, SIGKILL);
                        }
                        waitpid(process, null_mut(), 0);
                    }
                }
            }
        }
    }

    /// What says now and then that the program still wants the fork.
    pub fn sign_of_life(&self) -> Option<crate::hub::Here> {
        let Home::Machines(it) = self else { return None };
        let (id, service) = (it.id.clone(), it.service);
        Some(Box::new(move || drop(ask(service, &format!("ended {id}\n"), Duration::from_millis(500)))))
    }
}

pub struct Machines {
    service: SocketAddr,
    id: String,
    forked: bool,
    patience: Duration,
    wanted: HashMap<u32, u32>,
    ended: HashSet<u32>,
    looked: Option<Instant>,
    away: Option<Instant>,
    /// The program's address, until this is known to be a copy and on its own.
    before: Option<IpAddr>,
    /// The name that one program in this machine can have.
    only: Option<std::os::unix::net::UnixListener>,
}

/// An answer that is no answer, or the service's own no.
enum Not {
    There(io::Error),
    Allowed(String),
}

impl Not {
    fn say(self, service: SocketAddr) -> String {
        match self {
            Not::There(error) => format!("Braid's service at {service} does not answer: {error}"),
            Not::Allowed(why) => format!("Braid's service says: {why}"),
        }
    }
}

fn ask(service: SocketAddr, line: &str, long: Duration) -> Result<String, Not> {
    let talk = || {
        let mut stream = TcpStream::connect_timeout(&service, long)?;
        stream.set_read_timeout(Some(long))?;
        stream.set_write_timeout(Some(long))?;
        stream.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer)?;
        if answer.ends_with('\n') { Ok(answer) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
    };
    let answer: String = talk().map_err(Not::There)?;
    match answer.trim().strip_prefix("no ") {
        Some(why) => Err(Not::Allowed(why.into())),
        None => Ok(answer.trim().into()),
    }
}

/// Takes a copy out of the group of processes that the program was started in.
///
/// Who started the program with `vx machine exec` is connected to the first machine only. In a copy virtax's init
/// finds nobody at the other end, and ends that group: since 0.1.26 within 20 seconds.
unsafe fn on_its_own() {
    if setsid() >= 0 {
        return;
    }
    // It leads the group and can't leave it. Its child can, and has all that it has, as with BRAID_COPIES=processes.
    let child = fork();
    if child > 0 {
        let mut status = 0;
        while waitpid(child, &mut status, 0) < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {}
        _exit(if status & 127 == 0 { status >> 8 & 255 } else { 1 });
    }
    setsid();
}

impl Machines {
    fn new() -> Result<Machines, String> {
        let host = std::env::var("BRAID_SERVICE").unwrap_or_else(|_| "169.254.70.77".into());
        let service = (host.as_str(), PORT).to_socket_addrs().ok().and_then(|mut all| all.next());
        let mut id = [0; 16];
        std::fs::File::open("/dev/urandom").and_then(|mut it| it.read_exact(&mut id)).map_err(|it| it.to_string())?;
        Ok(Machines {
            service: service.ok_or(format!("there is no {host}"))?,
            id: id.iter().map(|byte| format!("{byte:02x}")).collect(),
            forked: false,
            patience: PATIENCE,
            wanted: HashMap::new(),
            ended: HashSet::new(),
            looked: None,
            away: None,
            before: None,
            only: None,
        })
    }

    fn ask(&self, what: &str, more: &str, long: Duration) -> Result<String, Not> {
        ask(self.service, &format!("{}\n", format!("{what} {} {more}", self.id).trim_end()), long)
    }

    unsafe fn leave_the_group(&mut self) {
        if self.before.take().is_some() {
            on_its_own();
        }
    }

    /// While the service is away a copy can't learn its number, but its address shows that it is one. It may not
    /// wait for the number: by the time the service is back, virtax's init would have ended it.
    fn leave_if_a_copy(&mut self) {
        if let (Some(before), Some(now)) = (self.before, self.address()) {
            if now != before {
                unsafe { self.leave_the_group() };
            }
        }
    }

    fn insist(&mut self, what: &str, more: &str, patience: Duration) -> Result<String, Not> {
        let (mut long, mut pause) = (Duration::from_millis(100), Duration::from_millis(10));
        let until = Instant::now() + patience;
        loop {
            match self.ask(what, more, long) {
                Err(Not::There(_)) if Instant::now() < until => {
                    self.leave_if_a_copy();
                    sleep(pause);
                }
                answer => return answer,
            }
            long = (2 * long).min(Duration::from_secs(2));
            pause = (2 * pause).min(Duration::from_millis(200));
        }
    }

    /// This machine's address, as the service sees it. Nothing is sent.
    fn address(&self) -> Option<IpAddr> {
        let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect(self.service).ok()?;
        Some(socket.local_addr().ok()?.ip())
    }

    fn fork(&mut self, copies: u32) -> Result<Who, String> {
        self.be_the_only_one()?;
        self.forked = true;
        let before = self.address();
        self.before = before;
        let who = self.wait_for_it(copies);
        if who.as_ref().map_or_else(|_| self.address() != before, |who| who.number > 0) {
            unsafe { self.leave_the_group() };
        }
        self.before = None;
        who.map_err(|why| {
            // A copy that can't find out which one it is may not go on as if it were the program.
            if self.address() != before {
                // It says that it ends, as its machine would go on, and nobody would know.
                let _ = self.insist("lost", "", PATIENCE);
                unsafe { _exit(1) };
            }
            why
        })
    }

    fn wait_for_it(&mut self, copies: u32) -> Result<Who, String> {
        // From here on the machine can be frozen. A copy that wakes in the middle of this is told that copies
        // can't fork. It is one.
        let mut said = None;
        match self.insist("fork", &copies.to_string(), AT_FIRST) {
            Ok(_) => {}
            Err(Not::Allowed(why)) => said = Some(Not::Allowed(why)),
            Err(away) => {
                self.patience = Duration::from_secs(1);
                self.away = Some(Instant::now());
                return Err(away.say(self.service));
            }
        }
        let (until, mut long) = (Instant::now() + PATIENCE, Duration::from_millis(100));
        loop {
            match self.ask("who", "", long) {
                Ok(answer) => {
                    let words: Vec<&str> = answer.split(' ').collect();
                    if let ["you", number, host, life] = words[..] {
                        let read = |text: &str| text.parse().map_err(|_| format!("the service said: {answer}"));
                        return Ok(Who { number: read(number)?, life: read(life)?, host: host.into() });
                    }
                }
                Err(Not::Allowed(why)) => return Err(said.unwrap_or(Not::Allowed(why)).say(self.service)),
                Err(away) if Instant::now() > until => return Err(away.say(self.service)),
                Err(_) => {
                    long = (long * 3 / 2).min(Duration::from_secs(2));
                    self.leave_if_a_copy();
                }
            }
            if Instant::now() > until {
                return Err(format!("the machine was not forked within {} seconds", PATIENCE.as_secs()));
            }
            sleep(Duration::from_millis(5));
        }
    }

    fn be_the_only_one(&mut self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;
            use std::os::unix::net::{SocketAddr, UnixListener};
            let name = SocketAddr::from_abstract_name("braid-fork").map_err(|error| error.to_string())?;
            let why = "another program in this machine is forked just now, and a machine has one fork at a time";
            self.only = Some(UnixListener::bind_addr(&name).map_err(|_| why)?);
        }
        Ok(())
    }

    fn ended(&mut self) -> Result<HashSet<u32>, String> {
        if self.looked.map_or(true, |at| at.elapsed() > LOOK) {
            let long = Duration::from_millis(500);
            // Said each time, as a service that crashed and is back may have forgotten.
            let mut answer = Ok(String::new());
            for (number, life) in &self.wanted {
                answer = answer.and_then(|_| self.ask("again", &format!("{number} {life}"), long));
            }
            match answer.and_then(|_| self.ask("ended", "", long)) {
                Ok(answer) => {
                    self.ended = answer.split(' ').skip(1).filter_map(|word| word.parse().ok()).collect();
                    self.away = None;
                }
                Err(Not::There(error)) => {
                    // The copies work on without the service, and send what they did to this program.
                    if self.away.get_or_insert_with(Instant::now).elapsed() > PATIENCE {
                        return Err(Not::There(error).say(self.service));
                    }
                }
                Err(no) => return Err(no.say(self.service)),
            }
            self.looked = Some(Instant::now());
        }
        Ok(self.ended.clone())
    }

    fn stop(&mut self, well: bool) {
        if std::mem::take(&mut self.forked) {
            if let Err(why) = self.insist("end", if well { "well" } else { "" }, self.patience) {
                eprintln!("braid: {}. Until it is back, what is left of a fork stays", why.say(self.service));
            }
        }
        self.only = None;
    }
}
