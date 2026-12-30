//! Forks the machine that asks for it, tells every copy which one it is, and removes the copies.
//!
//! It runs on every worker as a virtax host service, so machines reach it at one address. A caller
//! sends one line on a connection of its own and gets one line back:
//!
//! | The program says | It hears |
//! |-|-|
//! | `fork ID COPIES AGAIN` | `ok`, once the fork is under way. AGAIN is how often the program may be started again |
//! | `who ID`   | `wait`, or `you NUMBER ADDRESS LIFE`: 0 is the program itself, and the address is its. It may be in another machine by then |
//! | `ended ID` | `ended` and the numbers of the copies whose machines are gone |
//! | `again ID NUMBER LIFE` | `ok`: the copy is lost, and is made again. Its first life was 0 |
//! | `done ID`  | `ok`: a copy has nothing more to do, and the program has all it did |
//! | `lost ID`  | `ok`: a copy ends and could not tell the program, so its machine goes at once |
//! | `end ID`   | `ok`: the program is done with the fork, and all of it goes |
//! | `end ID well` | the same, and all copies are done, so some may stay for the next fork |
//!
//! or `no` and why. A machine has one fork at a time. The library sees to it that only one program asks, so a
//! new fork also says that the one before is over, whose program may have been killed.
//!
//! The program picks the ID, 32 hex digits. The machine can be frozen at any moment
//! after it asked, so a copy may wake without ever having heard an answer, and has to know what to
//! ask for.
//!
//! Nobody says who they are. The worker knows which machine a packet's address belongs to, and
//! virtax lets no machine send from another's.
//!
//! The service on the program's worker makes the fork and keeps track of it. A copy may run on another
//! worker and ask the service there, which has never heard of the fork. So what a copy needs to know is
//! in its machine's labels, which every worker can look up.
//!
//! Labels also say all that a service has to know to go on with a fork that it did not make. A service that is
//! started again, because it crashed or was replaced, takes up the forks of the programs on its worker, and
//! removes what is left of those that nobody will end any more.
//!
//! How many machines a fork may have besides the program's own is up to whoever runs the cluster, by the label
//! `braid-most` of the program's machine, or by BRAID_MOST for all that have no such label.
//!
//! A worker keeps the memory a machine was forked from for as long as it has such a machine, and brings it
//! from the pool again for the next one. So on every other worker one copy stays after a fork, paused, until
//! the next fork has copies there. Then only what the program wrote since has to come.
//!
//! When the worker of a program is lost, virtax leaves its machines where they are until it is back. But the point of
//! the program's fork is in the pool. So the service on another worker makes a machine from it, in which the program
//! wakes in the middle of its question, and is told that it is the program. It is told so only once the point says
//! that the fork is its own, so what that worker still knows of the fork no longer counts. All copies are made anew.

#[cfg(test)]
mod lost;
mod workers;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::future::IntoFuture;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};
use virtax::{
    Block, Client, Device, DiskId, Health, ListDisks, ListMachines, MachineId, Member, Membership, Net, NodeName, Phase, Placement, Point,
    PointId, PointState, RemoveDisks,
};
use workers::{Place, Workers};

const PORT: u16 = 7077;
const MOST_COPIES: u32 = 64;
/// How many forks of one machine there may be at once, with those that are going. Copies take longer to
/// go than to come, so a program that forks over and over would fill the worker with them.
const AT_ONCE: usize = 2;
/// A fork is removed when its program has said nothing for this long. It says something every minute.
const SILENCE: Duration = Duration::from_secs(15 * 60);
/// What a machine's disk may take of the pool at a fork. virtax hands the pool out in pieces of 64 MiB,
/// and a disk's layer takes one for its index and one for what was written.
const PIECES: u64 = 2 * (64 << 20);
/// How long copies stay for a next fork.
const STAY: Duration = Duration::from_secs(30);
/// After so many forks without a break no copy stays. virtax can have 64 layers of a machine's memory, one for
/// each fork, and merges them only while no other machine uses them.
const MOST_WITH_STAYING: u32 = 40;
/// After so many virtax has had to merge them.
const MERGED_AFTER: u32 = 64;
/// How long a program has to be without any copies for virtax to have merged its layers. It looks every 5 seconds.
const MERGED_IN: Duration = Duration::from_secs(8);
/// If the memory is not kept after this long, the copies that stay may be what virtax waits for.
const SLOW: Duration = Duration::from_secs(20);
/// How long a copy may take to run without any news of how far it is. virtax gives some every second when it
/// has much to fetch.
const START: Duration = Duration::from_secs(60);
/// The same while there is another worker to turn to.
const START_ELSEWHERE: Duration = Duration::from_secs(20);
/// How long to wait for a machine to stop before it is removed. One on a lost worker does not.
const STOP: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 60 });
/// How long to go on trying to remove a disk. A lost worker lets go of it only when it is back.
const LET_GO: Duration = Duration::from_secs(60 * 60);
/// How long it may take with news.
const LONGEST_START: Duration = Duration::from_secs(10 * 60);
/// What virtax says when a worker can never run a machine, mostly because its processor lacks something that
/// the machine uses. virtax goes on trying, and would for good.
const REFUSED: &str = "cannot be built on this worker";
/// The point, the machines and the disks of a fork are labelled with the fork's ID and the program's machine.
const LABEL: &str = "braid-fork";
const OF: &str = "braid-of";
/// The point and the machines have the address of the program.
const PROGRAM: &str = "braid-program";
/// The point says how many copies there are, and later that the fork is over.
const COPIES: &str = "braid-copies";
const ENDED: &str = "braid-ended";
/// A copy's machine has its number, and this if it is not removed as soon as it is done.
const NUMBER: &str = "braid-number";
const STAYS: &str = "braid-stays";
/// How often the copy was lost before, if it was.
const LIFE: &str = "braid-life";
/// On a program's machine: how many more machines a fork of it may have.
const MOST: &str = "braid-most";
/// The point says how often the program may still be started again, if its worker is lost.
const AGAIN: &str = "braid-again";
/// A machine in which a program goes on has the fork it woke in.
const WOKE_IN: &str = "braid-woke-in";
/// How often a service looks whether a worker is lost. virtax says so after 30 seconds.
const LOOK: Duration = Duration::from_secs(3);

type Failure = Box<dyn Error + Send + Sync>;

struct Fork {
    parent: MachineId,
    address: IpAddr,
    state: State,
    point: Option<PointId>,
    /// By their numbers.
    copies: BTreeMap<u32, Copy>,
    /// One of the machine's AT_ONCE. It is free again once all of the fork is gone.
    room: Option<OwnedSemaphorePermit>,
    /// When the program last asked something.
    heard: Instant,
    /// Ends the fork if the program can't.
    guard: Option<AbortHandle>,
    making: Vec<JoinHandle<()>>,
    /// How often the program may be started again.
    again: u32,
    /// Whether another service made it, so that there may be more of it than is known here.
    adopted: bool,
}

#[derive(Clone, PartialEq)]
enum State {
    /// The program's memory is not known to be kept yet, so an answer to the program could still
    /// end up in the copies' memory too.
    Capturing,
    Forked,
    Failed(String),
    /// It is over, and what is left of it is being removed.
    Ended,
}

#[derive(Default)]
struct Copy {
    /// How often it was lost before. The program counts, and what is known of earlier lives does not matter.
    life: u32,
    machine: Option<MachineId>,
    ended: bool,
    /// The other worker on which it is the one that may stay.
    stays: Option<NodeName>,
}

/// What is known of a program from one fork to the next.
struct Program {
    room: Arc<Semaphore>,
    /// How many forks there were since virtax could last merge the layers of its memory.
    forks: u32,
    /// The copies that stay, by worker.
    staying: HashMap<NodeName, MachineId>,
    /// When something last came or went.
    used: Instant,
}

impl Default for Program {
    fn default() -> Self {
        Self { room: Arc::new(Semaphore::new(AT_ONCE)), forks: 0, staying: HashMap::new(), used: Instant::now() }
    }
}

impl Program {
    fn has_forks(&self) -> bool {
        self.room.available_permits() < AT_ONCE
    }
}

/// What the labels of a copy's machine say.
struct Labelled {
    fork: String,
    number: u32,
    program: String,
    stays: bool,
    life: u32,
}

impl Labelled {
    /// Nothing, if the machine is not a copy.
    fn read(labels: &BTreeMap<String, String>) -> Result<Option<Self>, Failure> {
        let of = |label: &str| labels.get(label).cloned().ok_or(format!("the machine has no label {label}"));
        if !labels.contains_key(LABEL) {
            return Ok(None);
        }
        let stays = labels.contains_key(STAYS);
        let life = labels.get(LIFE).map_or(Ok(0), |life| life.parse())?;
        Ok(Some(Self { fork: of(LABEL)?, number: of(NUMBER)?.parse()?, program: of(PROGRAM)?, stays, life }))
    }
}

/// Why a copy does not run on a worker.
struct Unable {
    on: Option<NodeName>,
    why: String,
    /// Whether it is the same for every copy of this program.
    always: bool,
}

/// Where a program goes on that woke in a machine made from its point.
enum Woke {
    /// Nowhere: the machine is not such a one, or the fork is over.
    No,
    /// In that machine.
    Here,
    /// In another one, or still where it was.
    Elsewhere,
}

struct Service {
    client: Client,
    worker: tonic::transport::Channel,
    forks: Mutex<HashMap<String, Fork>>,
    /// The machines that have forks or had some a moment ago.
    programs: Mutex<HashMap<MachineId, Program>>,
    /// The workers that can't run copies of a program.
    unable: Mutex<HashMap<MachineId, HashSet<NodeName>>>,
    /// How many machines a fork may have besides the program's, if the program's has no label that says so.
    most: u32,
    /// The worker that this is on.
    here: NodeName,
    /// The forks whose programs are waking here, and are not to be asked about twice at once.
    waking: Mutex<HashSet<String>>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Failure> {
    let given = |name: &str| std::env::args().find_map(|it| it.strip_prefix(name).map(str::to_owned));
    let listen: IpAddr = given("--listen=").ok_or("no --listen=")?.parse()?;
    let socket = given("--worker=").ok_or("no --worker=")?;
    let here = NodeName::from(std::env::var("VIRTAX_NODE").map_err(|_| "no VIRTAX_NODE")?);
    let most = std::env::var("BRAID_MOST").map_or(Ok(MOST_COPIES - 1), |most| most.parse())?;
    let worker = tonic::transport::Endpoint::from_static("http://worker").connect_with_connector_lazy(
        tower::service_fn(move |_| {
            let socket = socket.clone();
            async move { UnixStream::connect(socket).await.map(hyper_util::rt::TokioIo::new) }
        }),
    );
    // From VIRTAX_API and VIRTAX_API_KEY, which the cluster's file sets.
    let client = Client::from_env().await?;
    let service = Arc::new(Service::new(client, worker, most, here));
    // Before anyone can ask for a new fork, so that all there is now is of an earlier service.
    service.take_over(&service.here).await?;
    let listener = TcpListener::bind((listen, PORT)).await?;
    println!("braidd listens on {listen}:{PORT}");
    tokio::spawn(service.clone().look_after_others());
    loop {
        match listener.accept().await {
            Ok((stream, caller)) => {
                let service = service.clone();
                tokio::spawn(async move {
                    // A caller that says nothing, or is frozen for good, is let go.
                    let _ = timeout(Duration::from_secs(5), service.serve(stream, caller)).await;
                });
            }
            Err(error) => {
                eprintln!("cannot take a connection: {error}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

impl Service {
    fn new(client: Client, worker: tonic::transport::Channel, most: u32, here: NodeName) -> Self {
        Self {
            client,
            worker,
            forks: Mutex::default(),
            programs: Mutex::default(),
            unable: Mutex::default(),
            most,
            here,
            waking: Mutex::default(),
        }
    }

    fn forks(&self) -> MutexGuard<'_, HashMap<String, Fork>> {
        self.forks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn programs(&self) -> MutexGuard<'_, HashMap<MachineId, Program>> {
        self.programs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unable(&self) -> MutexGuard<'_, HashMap<MachineId, HashSet<NodeName>>> {
        self.unable.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waking(&self) -> MutexGuard<'_, HashSet<String>> {
        self.waking.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Does something with a fork, unless it is over.
    fn with<T>(&self, id: &str, what: impl FnOnce(&mut Fork) -> T) -> Option<T> {
        self.forks().get_mut(id).filter(|fork| fork.state != State::Ended).map(what)
    }

    async fn serve(self: Arc<Self>, mut stream: TcpStream, caller: SocketAddr) -> Result<(), Failure> {
        let mut line = String::new();
        let (read, mut write) = stream.split();
        BufReader::new(read.take(100)).read_line(&mut line).await?;
        let answer = match self.answer(line.trim_end(), caller.ip()).await {
            Ok(answer) => answer,
            Err(error) => format!("no {}", error.to_string().replace('\n', " ")),
        };
        if answer.is_empty() {
            return Ok(());
        }
        write.write_all(format!("{answer}\n").as_bytes()).await?;
        Ok(())
    }

    /// What the service says to that. Nothing means that it can't tell just now, and is to be asked again: a "no"
    /// is final, and ends a copy.
    async fn answer(self: &Arc<Self>, line: &str, address: IpAddr) -> Result<String, Failure> {
        let words: Vec<&str> = line.split(' ').collect();
        let (what, id) = match words[..] {
            [what, id, ..] if id.len() == 32 && id.bytes().all(|it| it.is_ascii_hexdigit()) => (what, id),
            _ => return Err("there is no such question".into()),
        };
        let later = |error: Failure| {
            eprintln!("fork {id}: cannot answer {address} just now: {error}");
            Ok(String::new())
        };
        let caller = match self.who_is(address).await {
            Ok(caller) => caller,
            Err(error) => return later(error),
        };
        let its_own = self.forks().get(id).is_some_and(|fork| fork.parent == caller);
        if !its_own {
            let copy = match self.labelled(&caller).await {
                Ok(copy) => copy,
                Err(error) => return later(error),
            };
            if let Some(copy) = copy {
                return match what {
                    "fork" => Err("a copy can't fork".into()),
                    _ if copy.fork != id => Err("that is not for you to ask".into()),
                    "who" => Ok(format!("you {} {} {}", copy.number, copy.program, copy.life)),
                    // It stays until the program is done with the fork.
                    "done" if copy.stays => Ok("ok".into()),
                    "done" | "lost" => {
                        let service = self.clone();
                        tokio::spawn(async move { service.remove(&caller).await });
                        Ok("ok".into())
                    }
                    _ => Err("that is not for you to ask".into()),
                };
            }
            // It may be a fork from before this service was started, or before the program was moved here.
            let mut there_is = match self.look_for(id, &caller).await {
                Ok(there_is) => there_is,
                Err(error) => return later(error),
            };
            if !there_is && what != "end" {
                if what == "lost" {
                    return match self.client.machine(&caller).get().await {
                        // It woke here and found out that it is not wanted, or could not find out.
                        Ok(it) if it.labels.get(WOKE_IN).is_some_and(|it| it == id) => {
                            let service = self.clone();
                            tokio::spawn(async move { service.remove(&caller).await });
                            Ok("ok".into())
                        }
                        Ok(_) => Err("that is not for you to ask".into()),
                        Err(error) => later(error.into()),
                    };
                }
                there_is = match self.wake(id, &caller, address).await {
                    Ok(Woke::Here) => true,
                    Ok(Woke::Elsewhere) => return Err("this program goes on in another machine".into()),
                    Ok(Woke::No) => false,
                    Err(error) => return later(error),
                };
            }
            if !there_is {
                return match what {
                    "fork" => {
                        let copies = words.get(2).ok_or("how many copies?")?.parse()?;
                        let again = words.get(3).map_or(Ok(0), |again| again.parse())?;
                        self.fork(id, copies, again, caller, address)
                    }
                    // Ended already, and that is what the program wants.
                    "end" => Ok("ok".into()),
                    _ => Err("there is no such fork. If Braid's service was just started again, it was too early \
                              in the fork to go on with it"
                        .into()),
                };
            }
        }

        let state = {
            let mut forks = self.forks();
            let fork = forks.get_mut(id).ok_or("there is no such fork")?;
            fork.heard = Instant::now();
            fork.state.clone()
        };
        match (what, state) {
            // It did not hear the answer, and asks again.
            ("fork", _) => Ok("ok".into()),
            ("end", _) => {
                self.end(id, words.get(2) == Some(&"well")).await;
                Ok("ok".into())
            }
            ("who" | "ended" | "again", State::Failed(why)) => Err(why.into()),
            ("who" | "ended" | "again", State::Ended) => Err("the fork is over".into()),
            ("who", State::Capturing) => Ok("wait".into()),
            ("who", State::Forked) => Ok(format!("you 0 {address} 0")),
            ("again", State::Forked) => {
                let number = words.get(2).ok_or("which copy?")?.parse()?;
                self.again(id, number, words.get(3).ok_or("in which life?")?.parse()?)?;
                Ok("ok".into())
            }
            ("ended", _) => {
                let forks = self.forks();
                let copies = forks.get(id).into_iter().flat_map(|fork| &fork.copies);
                Ok(copies.filter(|it| it.1.ended).fold("ended".into(), |all, copy| format!("{all} {}", copy.0)))
            }
            _ => Err("that is not for you to ask".into()),
        }
    }

    /// Which copy of which fork the machine is, if it is one.
    async fn labelled(&self, machine: &MachineId) -> Result<Option<Labelled>, Failure> {
        Labelled::read(&self.client.machine(machine).get().await?.labels)
    }

    /// The machine on this worker that has the address.
    async fn who_is(&self, address: IpAddr) -> Result<MachineId, Failure> {
        #[derive(Clone, PartialEq, prost::Message)]
        struct WhoIsRequest {
            #[prost(string, tag = "1")]
            address: String,
        }
        /// Of all that the worker says, only this is needed.
        #[derive(Clone, PartialEq, prost::Message)]
        struct Placed {
            #[prost(string, tag = "1")]
            id: String,
        }
        let mut worker = tonic::client::Grpc::new(self.worker.clone());
        worker.ready().await?;
        let request = tonic::Request::new(WhoIsRequest { address: address.to_canonical().to_string() });
        let path = tonic::codegen::http::uri::PathAndQuery::from_static("/virtax.cluster.Hosted/WhoIs");
        let codec = tonic_prost::ProstCodec::<WhoIsRequest, Placed>::default();
        let answer = worker.unary(request, path, codec).await.map_err(|status| status.message().to_owned())?;
        Ok(MachineId::from(answer.into_inner().id))
    }

    fn fork(
        self: &Arc<Self>,
        id: &str,
        copies: u32,
        again: u32,
        parent: MachineId,
        address: IpAddr,
    ) -> Result<String, Failure> {
        if !(2..=MOST_COPIES).contains(&copies) {
            return Err(format!("a fork has 2 to {MOST_COPIES} copies").into());
        }
        let mut forks = self.forks();
        if let Some(fork) = forks.get(id) {
            // It asked twice, and the first is quicker by now.
            return if fork.parent == parent { Ok("ok".into()) } else { Err("this ID is taken".into()) };
        }
        for (old, _) in forks.iter().filter(|(_, fork)| fork.parent == parent && fork.state != State::Ended) {
            eprintln!("fork {old}: its program is gone, as there is a new fork");
            let (service, old) = (self.clone(), old.clone());
            tokio::spawn(async move { service.end(&old, false).await });
        }
        // This program runs one task at a time, so neither of these begins before the fork is in the list.
        let guard = Some(self.guard(id, &parent));
        let making = {
            let (service, id) = (self.clone(), id.to_owned());
            tokio::spawn(async move {
                if let Err(error) = service.clone().make(&id, copies).await {
                    service.fail(&id, &error);
                }
            })
        };
        let fork = Fork {
            parent,
            address,
            state: State::Capturing,
            point: None,
            copies: BTreeMap::new(),
            room: None,
            heard: Instant::now(),
            guard,
            making: vec![making],
            again,
            adopted: false,
        };
        forks.insert(id.into(), fork);
        Ok("ok".into())
    }

    fn fail(&self, id: &str, why: &Failure) {
        eprintln!("fork {id}: {why}");
        self.with(id, |fork| fork.state = State::Failed(why.to_string()));
    }

    /// Ends the fork when the program's machine is gone, or the program has been silent for too long.
    fn guard(self: &Arc<Self>, id: &str, parent: &MachineId) -> AbortHandle {
        let (service, id, parent) = (self.clone(), id.to_owned(), parent.clone());
        let watch = tokio::spawn(async move {
            tokio::select! {
                why = service.gone(&parent) => {
                    let why = why.map_or(String::new(), |why| format!(": {why}"));
                    eprintln!("fork {id}: the program's machine is gone{why}");
                }
                () = service.silent(&id) => eprintln!("fork {id}: the program has been silent for too long"),
            }
            // A task of its own, as this one is stopped when the fork ends.
            tokio::spawn(async move { service.end(&id, false).await });
        });
        watch.abort_handle()
    }

    /// Returns once the program has said nothing of the fork for too long.
    async fn silent(&self, id: &str) {
        while let Some(heard) = self.with(id, |fork| fork.heard) {
            match SILENCE.checked_sub(heard.elapsed()) {
                Some(left) => sleep(left).await,
                None => return,
            }
        }
    }

    /// Returns once the machine has stopped or is no more, and says why if virtax does.
    async fn gone(&self, machine: &MachineId) -> Option<String> {
        loop {
            match self.client.machine(machine).until(Phase::Stopped).await {
                Ok(it) => return it.called_off.map(|off| off.why),
                Err(virtax::Error::Missing(_)) => return None,
                // The cluster does not answer just now. That says nothing of the machine.
                Err(error) => eprintln!("cannot watch {machine}, and try again: {error}"),
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    /// Sees to it that the fork's copy is known to have ended when its machine is gone.
    fn watch(self: &Arc<Self>, id: &str, number: u32, machine: MachineId) {
        let (service, id) = (self.clone(), id.to_owned());
        tokio::spawn(async move {
            if let Some(why) = service.gone(&machine).await {
                eprintln!("fork {id}: the machine of copy {number} stopped: {why}");
            }
            service.with(&id, |fork| {
                if let Some(copy) = fork.copies.get_mut(&number).filter(|copy| copy.machine == Some(machine)) {
                    copy.ended = true;
                }
            });
        });
    }

    /// Refuses a fork that the pool may have no room for. Without room machines don't fail: their
    /// writes wait, and then nothing ends any more, not even the removal of what takes the room.
    ///
    /// A program that forks often gets here by itself. Each fork freezes a layer of the program's own
    /// disk, and virtax keeps those for as long as the disk exists.
    async fn has_room(&self, copies: u32) -> Result<(), Failure> {
        let pool = self.client.pool().await?;
        let size: u64 = pool.volumes.iter().map(|volume| volume.size.get()).sum();
        let used: u64 = pool.volumes.iter().map(|volume| volume.used.get()).sum();
        let kept = pool.reserve.get();
        let need = u64::from(copies) * PIECES;
        if size.saturating_sub(used).saturating_sub(kept) < need {
            let mib = |bytes: u64| bytes >> 20;
            return Err(format!(
                "virtax's pool has no room for this fork: {} of {} MiB are used, virtax keeps {} MiB free, and \
                 the fork may take {} MiB",
                mib(used), mib(size), mib(kept), mib(need)
            )
            .into());
        }
        Ok(())
    }

    /// Refuses a fork of more machines than the program may have.
    async fn is_allowed(&self, parent: &MachineId, copies: u32) -> Result<(), Failure> {
        let program = self.client.machine(parent).get().await?;
        let most = match program.labels.get(MOST) {
            Some(most) => most.parse().map_err(|_| format!("the machine's label {MOST} is {most}, not a number"))?,
            None => self.most,
        };
        if copies - 1 > most {
            return Err(format!(
                "a fork of {copies} takes {} more machines, and this program may have {most}: a fork of {} at most",
                copies - 1,
                most + 1
            )
            .into());
        }
        Ok(())
    }

    /// Makes a lost copy once more, from the same point as the first time.
    fn again(self: &Arc<Self>, id: &str, number: u32, life: u32) -> Result<(), Failure> {
        let known = self.with(id, |fork| {
            let copy = fork.copies.get_mut(&number)?;
            // It asks more than once, in case it was not heard or the service has forgotten.
            let lost = (copy.life < life).then(|| std::mem::replace(copy, Copy { life, ..Copy::default() }));
            Some((lost?.machine, fork.point.clone()?, fork.parent.clone(), fork.address.to_string()))
        });
        let Some(Some((lost, point, parent, address))) = known else {
            let is_there = self.with(id, |fork| fork.copies.contains_key(&number)) == Some(true);
            return if is_there { Ok(()) } else { Err(format!("there is no copy {number}").into()) };
        };
        let making = {
            let (service, id) = (self.clone(), id.to_owned());
            tokio::spawn(async move {
                let start = Instant::now();
                let made = service.make_again(&id, (number, life), lost, &point, &parent, &address).await;
                if let Err(error) = made {
                    eprintln!("fork {id}: copy {number} is not made again: {error}");
                    // The program finds it lost once more, and decides.
                    service.with(&id, |fork| {
                        if let Some(copy) = fork.copies.get_mut(&number).filter(|copy| copy.life == life) {
                            copy.ended = true;
                        }
                    });
                    return;
                }
                println!("fork {id}: copy {number} was lost, and made again in {} ms", start.elapsed().as_millis());
            })
        };
        self.with(id, |fork| fork.making.push(making));
        Ok(())
    }

    async fn make_again(
        self: &Arc<Self>,
        id: &str,
        which: (u32, u32),
        lost: Option<MachineId>,
        point: &PointId,
        parent: &MachineId,
        address: &str,
    ) -> Result<(), Failure> {
        let mut was_on = None;
        if let Some(lost) = lost {
            // It may be out of reach only for a while. What it does then does not count, so it can go whenever.
            if let Ok(Ok(it)) = timeout(Duration::from_secs(5), self.client.machine(&lost).get().into_future()).await {
                was_on = it.on;
            }
            let service = self.clone();
            tokio::spawn(async move { service.remove(&lost).await });
        }
        self.has_room(1).await?;
        let point = self.client.point(point).ready().await?;
        let mut workers = self.workers(parent).await?;
        // What was wrong with that worker may still be.
        if let Some(worker) = was_on {
            workers.avoid(&worker);
        }
        self.copy(id, which, &point, address, &Mutex::new(workers)).await
    }

    async fn make(self: Arc<Self>, id: &str, copies: u32) -> Result<(), Failure> {
        let ended = || Failure::from("the fork was ended");
        let (parent, address, again) =
            self.with(id, |fork| (fork.parent.clone(), fork.address.to_string(), fork.again)).ok_or_else(ended)?;
        self.is_allowed(&parent, copies).await?;
        let room = self.programs().entry(parent.clone()).or_default().room.clone();
        let room = room.acquire_owned().await?;
        self.with(id, |fork| fork.room = Some(room)).ok_or_else(ended)?;
        if let Some(program) = self.programs().get_mut(&parent) {
            let alone = program.room.available_permits() == AT_ONCE - 1 && program.staying.is_empty();
            if program.forks >= MERGED_AFTER || (alone && program.used.elapsed() >= MERGED_IN) {
                program.forks = 0;
            }
            program.forks += 1;
        }
        self.has_room(copies).await?;
        let start = Instant::now();
        let slow = {
            let (service, parent) = (self.clone(), parent.clone());
            tokio::spawn(async move {
                sleep(SLOW).await;
                // A task of its own, as this one is stopped once the memory is kept.
                tokio::spawn(async move { service.let_go(&parent).await });
            })
        };
        let capture = self.client.machine(&parent).capture().name(format!("braid {id}"));
        let capture = capture.label(LABEL, id).label(OF, parent.as_str()).label(PROGRAM, &address);
        let point = capture.label(COPIES, copies.to_string()).label(AGAIN, again.to_string()).await?;
        // Known at once, so that it is removed whatever happens next.
        if self.with(id, |fork| fork.point = Some(point.id.clone())).is_none() {
            self.client.point(&point.id).remove().await?;
            return Err(ended());
        }
        let point = self.client.point(&point.id).ready().await;
        slow.abort();
        let point = point?;
        if let PointState::Failed { why } = &point.state {
            return Err(format!("the machine's memory could not be kept: {why}").into());
        }
        // From here on nothing the program hears can be in the copies' memory.
        self.with(id, |fork| fork.state = State::Forked).ok_or_else(ended)?;
        println!("fork {id}: the point was ready after {} ms", start.elapsed().as_millis());

        self.all_copies(id, copies, point, &parent, address).await?;
        println!("fork {id}: all copies ran after {} ms", start.elapsed().as_millis());
        Ok(())
    }

    /// Makes every copy of a fork for the first time.
    async fn all_copies(
        self: &Arc<Self>,
        id: &str,
        copies: u32,
        point: Point,
        parent: &MachineId,
        address: String,
    ) -> Result<(), Failure> {
        let (point, workers) = (Arc::new(point), Arc::new(Mutex::new(self.workers(parent).await?)));
        let mut making = JoinSet::new();
        for number in 1..copies {
            let (service, id, point) = (self.clone(), id.to_owned(), point.clone());
            let (address, workers) = (address.clone(), workers.clone());
            making.spawn(async move { service.copy(&id, (number, 0), &point, &address, &workers).await });
        }
        // The program hears of the first failure at once. The others are still waited for: none may be stopped
        // between making something and saying so.
        while let Some(made) = making.join_next().await {
            if let Err(error) = made.map_err(Failure::from).flatten() {
                self.fail(id, &error);
            }
        }
        Ok(())
    }

    /// Where copies can go. virtax would count the copies that stay, so this is not left to it.
    async fn workers(&self, parent: &MachineId) -> Result<Workers, Failure> {
        let program = self.client.machine(parent);
        let (program, nodes) = tokio::try_join!(program.get(), self.client.nodes())?;
        let unable = self.unable().get(parent).cloned().unwrap_or_default();
        let workers = nodes.members.into_iter().filter_map(|member| match member {
            Member::Worker(it)
                if it.membership == Membership::Serving
                    && it.placement == Placement::Included
                    && it.health == Health::Alive
                    && !unable.contains(&it.name) =>
            {
                Some((it.name, u64::from(it.cpus.unwrap_or(1).max(1))))
            }
            _ => None,
        });
        Ok(Workers::new(workers.collect(), program.on))
    }

    /// Makes one copy of the machine on the first worker that can run it, and watches it from then on. A copy is
    /// known by its number and by which of its lives this is.
    async fn copy(
        self: &Arc<Self>,
        id: &str,
        (number, life): (u32, u32),
        point: &Point,
        program: &str,
        workers: &Mutex<Workers>,
    ) -> Result<(), Failure> {
        let choose = || {
            let mut workers = workers.lock().unwrap_or_else(PoisonError::into_inner);
            let place = workers.choose()?;
            // The next fork has its own copy there, not one that was made late.
            let place = Place { stays: place.stays && life == 0, ..place };
            Some((place, if workers.has_others() { START_ELSEWHERE } else { START }))
        };
        let give_up = |on: &NodeName| workers.lock().unwrap_or_else(PoisonError::into_inner).give_up(on);
        let mut why = String::from("no worker of the cluster takes machines now");
        let mut disks = None;
        while let Some((place, patience)) = choose() {
            // Not always the machine that the point was taken of.
            let Some(parent) = self.with(id, |fork| fork.parent.clone()) else { return Ok(()) };
            let labels = [(LABEL, id), (OF, parent.as_str())];
            let start = Instant::now();
            let ready = match disks.take() {
                Some(ready) => ready,
                None => self.disks(&name(id, (number, life)), &labels, point).await?,
            };
            let disks_after = start.elapsed().as_millis();
            let machine = match self.create(id, (number, life), point, (&parent, program), &place, &ready).await? {
                Ok(machine) => machine,
                Err(full) => {
                    why = full;
                    give_up(&place.on);
                    disks = Some(ready);
                    continue;
                }
            };
            let made_after = start.elapsed().as_millis();
            // Known at once, so that it is removed whatever happens next.
            let known = self.with(id, |fork| {
                let copy = fork.copies.entry(number).or_default();
                let latest = copy.life <= life;
                if latest {
                    *copy = Copy { life, machine: Some(machine.clone()), ..Copy::default() };
                }
                latest
            });
            if known != Some(true) {
                self.remove(&machine).await;
                return Ok(());
            }
            match self.runs(&machine, patience).await {
                Ok(on) => {
                    // It may have been put on another worker than it was asked to be.
                    if place.stays && on.as_ref() == Some(&place.on) {
                        self.with(id, |fork| {
                            if let Some(copy) = fork.copies.get_mut(&number) {
                                copy.stays = on.clone();
                            }
                        });
                    }
                    println!(
                        "fork {id}: copy {number} on {}: disks after {disks_after} ms, made after {made_after} ms, \
                         ran after {} ms",
                        on.as_ref().map_or("no worker", |on| on.as_str()),
                        start.elapsed().as_millis()
                    );
                    self.watch(id, number, machine);
                    return Ok(());
                }
                Err(unable) => {
                    let on = unable.on.unwrap_or(place.on);
                    let after = start.elapsed().as_millis();
                    eprintln!("fork {id}: copy {number} can't run on {on}, known after {after} ms: {}", unable.why);
                    give_up(&on);
                    if unable.always
                        && let Some(parent) = self.with(id, |fork| fork.parent.clone())
                    {
                        self.unable().entry(parent).or_default().insert(on);
                    }
                    why = unable.why;
                    let service = self.clone();
                    tokio::spawn(async move { service.remove(&machine).await });
                }
            }
        }
        Err(format!("copy {number} can't run on any worker. The last said: {why}").into())
    }

    /// A copy of each of the machine's disks: the one it boots from, and its other devices.
    async fn disks(
        &self,
        name: &str,
        labels: &[(&str, &str)],
        point: &Point,
    ) -> Result<(DiskId, Vec<Device>), Failure> {
        let mut boot = None;
        let mut devices = Vec::new();
        for device in &point.shape.devices {
            match device {
                Device::Net(net) => {
                    devices.push(Device::Net(Net::new(&net.name, net.network.clone()).egress(net.egress.clone())));
                }
                Device::Block(block) => {
                    let frozen = point.disk(&block.name).ok_or("a disk of the machine is not in its point")?;
                    let copy = self.client.disk(frozen).copy().name(name);
                    let disk = labels.iter().fold(copy, |copy, (key, value)| copy.label(*key, *value)).wait().await?;
                    if block.is_boot() {
                        boot = Some(disk.id);
                    } else {
                        let mut copy = Block::new(&block.name, disk.id);
                        copy.mount_at = block.mount_at.clone();
                        devices.push(Device::Block(copy));
                    }
                }
            }
        }
        Ok((boot.ok_or("the machine has no boot disk")?, devices))
    }

    /// Makes the machine, unless its worker is full: other programs may have filled it. Then it answers why.
    async fn create(
        &self,
        id: &str,
        (number, life): (u32, u32),
        point: &Point,
        (parent, program): (&MachineId, &str),
        place: &Place,
        (boot, devices): &(DiskId, Vec<Device>),
    ) -> Result<Result<MachineId, String>, Failure> {
        let mut asked = self
            .client
            .machines()
            .create_from_point(&point.id, boot)
            .name(name(id, (number, life)))
            .label(LABEL, id)
            .label(OF, parent.as_str())
            .label(NUMBER, number.to_string())
            .label(PROGRAM, program)
            .on(&place.on);
        if place.stays {
            asked = asked.label(STAYS, "yes");
        }
        if life > 0 {
            asked = asked.label(LIFE, life.to_string());
        }
        for device in devices.iter().cloned() {
            asked = match device {
                Device::Net(net) => asked.net(net),
                Device::Block(block) => asked.block(block),
            };
        }
        match asked.await {
            Ok(machine) => Ok(Ok(machine.id)),
            Err(virtax::Error::Exhausted(full)) => Ok(Err(full.to_string())),
            Err(error) => Err(error.into()),
        }
    }

    /// Waits until a new machine runs, and says where. Or says why it won't, at the latest when there has been no
    /// news of it for as long as `patience`.
    async fn runs(&self, machine: &MachineId, patience: Duration) -> Result<Option<NodeName>, Unable> {
        let start = Instant::now();
        let mut changes = self.client.machine(machine).watch();
        let mut unable = Unable { on: None, why: "nothing is known of why".into(), always: false };
        loop {
            let left = patience.min(LONGEST_START.saturating_sub(start.elapsed()));
            match timeout(left, changes.next()).await {
                Ok(Some(Ok(now))) => {
                    if now.phase == Phase::Running {
                        return Ok(now.on);
                    }
                    unable.on = now.on.or(unable.on);
                    if let Some(why) = now.waiting {
                        unable.always = why.contains(REFUSED);
                        unable.why = why;
                        if unable.always {
                            return Err(unable);
                        }
                    }
                }
                // The cluster does not answer just now.
                Ok(Some(Err(error))) => {
                    unable.why = error.to_string();
                    sleep(Duration::from_secs(1)).await;
                    changes = self.client.machine(machine).watch();
                }
                Ok(None) => {
                    unable.why = "its machine was removed".into();
                    return Err(unable);
                }
                Err(_) => {
                    unable.why = format!("it did not run after {} s: {}", start.elapsed().as_secs(), unable.why);
                    return Err(unable);
                }
            }
        }
    }

    /// Ends a fork. The point says so from then on, for a service that is started after this one.
    async fn end(self: &Arc<Self>, id: &str, well: bool) {
        let over = self.with(id, |fork| {
            if let Some(guard) = fork.guard.take() {
                guard.abort();
            }
            fork.state = State::Ended;
            Fork {
                parent: fork.parent.clone(),
                address: fork.address,
                state: State::Ended,
                point: fork.point.clone(),
                copies: std::mem::take(&mut fork.copies),
                room: fork.room.take(),
                heard: fork.heard,
                guard: None,
                making: std::mem::take(&mut fork.making),
                again: fork.again,
                adopted: fork.adopted,
            }
        });
        let Some(mut over) = over else { return };
        if let Some(point) = over.point.clone()
            && let Ok(Ok(now)) = timeout(Duration::from_secs(1), self.client.point(&point).get().into_future()).await
            && now.labels.get(OF).is_some_and(|of| of != over.parent.as_str())
        {
            eprintln!("fork {id}: the program was started again elsewhere, and the point is its");
            over.point = None;
        }
        if let Some(point) = &over.point {
            let labels = [(LABEL, id), (OF, over.parent.as_str()), (ENDED, "yes")];
            let said = self.client.point(point).update().labels(labels).into_future();
            if !matches!(timeout(Duration::from_secs(1), said).await, Ok(Ok(_))) {
                eprintln!("fork {id}: its point does not say that it is over");
            }
        }
        tokio::spawn(self.clone().clean(id.to_owned(), over, well));
    }

    /// Removes all of a fork that is over, but for the copies that stay for the next one.
    async fn clean(self: Arc<Self>, id: String, fork: Fork, well: bool) {
        let start = Instant::now();
        let may_stay = well
            && !fork.adopted
            && self.programs().get(&fork.parent).is_some_and(|it| it.forks < MOST_WITH_STAYING);
        let mut going = JoinSet::new();
        for copy in fork.copies.into_values() {
            let Some(machine) = copy.machine else { continue };
            let service = self.clone();
            let parent = fork.parent.clone();
            going.spawn(async move {
                let mut goes = Some(machine.clone());
                if may_stay
                    && !copy.ended
                    && let Some(worker) = copy.stays
                    // It would go on with whatever else runs in the machine.
                    && service.client.machine(&machine).pause().await.is_ok()
                {
                    // The one that was there before goes instead.
                    goes = service.programs().entry(parent).or_default().staying.insert(worker, machine);
                }
                if let Some(machine) = goes {
                    service.remove(&machine).await;
                }
            });
        }
        while going.join_next().await.is_some() {}
        if !may_stay {
            self.let_go(&fork.parent).await;
        }
        // What is still being made is made by now or won't be.
        for making in fork.making {
            let _ = timeout(LONGEST_START, making).await;
        }
        if !well || fork.adopted {
            self.strays(&id, &fork.parent).await;
        }
        if let Some(point) = fork.point {
            match self.client.point(&point).remove().await {
                Ok(_) | Err(virtax::Error::Missing(_)) => {}
                Err(error) => eprintln!("fork {id}: its point stays: {error}"),
            }
        }
        println!("fork {id}: gone {} ms after it ended", start.elapsed().as_millis());
        drop(fork.room);
        self.forks().remove(&id);
        if let Some(program) = self.programs().get_mut(&fork.parent) {
            program.used = Instant::now();
        }
        let service = self.clone();
        tokio::spawn(async move {
            sleep(STAY).await;
            let unused = |it: &Program| !it.has_forks() && it.used.elapsed() >= STAY;
            let left = {
                let mut programs = service.programs();
                if programs.get(&fork.parent).is_some_and(unused) { programs.remove(&fork.parent) } else { None }
            };
            for machine in left.into_iter().flat_map(|it| it.staying.into_values()) {
                service.remove(&machine).await;
            }
        });
    }

    /// Removes the machines and disks of a fork that nobody knew of, if they are of this machine's program: it may
    /// have been started again in another one, and have copies there.
    async fn strays(self: &Arc<Self>, id: &str, parent: &MachineId) {
        let machines = self.client.machines().list().label(LABEL, id).label(OF, parent.as_str());
        let disks = self.client.disks().list().label(LABEL, id).label(OF, parent.as_str());
        self.all_of(id, machines, disks).await;
    }

    /// Removes everything of a program that goes on in another machine: also the copies of earlier forks that stayed,
    /// which only the service on the lost worker knew.
    async fn left_by(self: &Arc<Self>, id: &str, before: &MachineId) {
        let (machines, disks) = (self.client.machines().list(), self.client.disks().list());
        self.all_of(id, machines.label(OF, before.as_str()), disks.label(OF, before.as_str())).await;
        match self.client.points().list().label(OF, before.as_str()).await {
            Ok(points) => {
                for point in points {
                    match self.client.point(&point.id).remove().await {
                        Ok(_) | Err(virtax::Error::Missing(_)) => {}
                        Err(error) => eprintln!("the point {} stays: {error}", point.id),
                    }
                }
            }
            Err(error) => eprintln!("fork {id}: cannot look for earlier points of its program: {error}"),
        }
    }

    async fn all_of(self: &Arc<Self>, id: &str, machines: ListMachines, disks: ListDisks) {
        match machines.await {
            Ok(machines) => {
                // All at once, as one on a worker that is lost takes long.
                let mut going = JoinSet::new();
                for machine in machines {
                    let service = self.clone();
                    going.spawn(async move { service.remove(&machine.id).await });
                }
                while going.join_next().await.is_some() {}
            }
            Err(error) => eprintln!("fork {id}: cannot look for more of its machines: {error}"),
        }
        match disks.await {
            Ok(disks) => {
                for disk in disks {
                    self.remove_disk(&disk.id).await;
                }
            }
            Err(error) => eprintln!("fork {id}: cannot look for more of its disks: {error}"),
        }
    }

    /// Removes a disk, or goes on trying: one that was on a lost worker can be removed only once that is back.
    async fn remove_disk(&self, disk: &DiskId) {
        match self.client.disk(disk).remove().await {
            Ok(_) | Err(virtax::Error::Missing(_)) => return,
            Err(error) => eprintln!("the disk {disk} stays for now: {error}"),
        }
        let (client, disk) = (self.client.clone(), disk.clone());
        tokio::spawn(async move {
            let (start, mut pause) = (Instant::now(), Duration::from_secs(1));
            loop {
                sleep(pause).await;
                pause = (2 * pause).min(Duration::from_secs(20));
                match client.disk(&disk).remove().await {
                    Ok(_) | Err(virtax::Error::Missing(_)) => return,
                    Err(error) if start.elapsed() > LET_GO => return eprintln!("the disk {disk} stays: {error}"),
                    Err(_) => {}
                }
            }
        });
    }

    /// Goes on where a service before this one stopped: takes up the forks of the programs on this worker, and
    /// removes everything else of theirs. The services on other workers see to the rest. What belongs to a program
    /// that is no more is nobody's, so whoever finds it removes it.
    async fn take_over(self: &Arc<Self>, here: &NodeName) -> Result<(), Failure> {
        let (points, machines, disks) = tokio::try_join!(
            self.client.points().list().into_future(),
            self.client.machines().list().into_future(),
            self.client.disks().list().into_future(),
        )?;
        let of = |labels: &BTreeMap<String, String>| {
            Some((labels.get(LABEL)?.clone(), MachineId::from(labels.get(OF)?.as_str())))
        };
        let mut living = HashSet::new();
        let mut ours = HashMap::new();
        for (_, parent) in points
            .iter()
            .filter_map(|it| of(&it.labels))
            .chain(machines.iter().filter_map(|it| of(&it.labels)))
            .chain(disks.iter().filter_map(|it| of(&it.labels)))
        {
            // All machines were listed at once, so no more has to be asked.
            let program = machines.iter().find(|it| it.id == parent);
            let gone = program.is_none_or(|it| it.on.is_none() && it.wanted == Phase::Stopped);
            ours.insert(parent, (gone, program.is_some_and(|it| it.on.as_ref() == Some(here))));
        }
        for point in &points {
            if let Some((id, parent)) = of(&point.labels)
                && ours.get(&parent) == Some(&(false, true))
                && !point.labels.contains_key(ENDED)
            {
                match self.adopt(&id, point, &parent).await {
                    Ok(()) => _ = living.insert(id),
                    Err(error) => eprintln!("fork {id}: cannot go on with it: {error}"),
                }
            }
        }
        let over = |labels: &BTreeMap<String, String>| {
            of(labels).is_some_and(|(id, parent)| {
                ours.get(&parent).is_some_and(|(gone, here)| *gone || *here) && !living.contains(&id)
            })
        };
        let machines: Vec<_> = machines.into_iter().filter(|it| over(&it.labels)).map(|it| it.id).collect();
        let disks: Vec<_> = disks.into_iter().filter(|it| over(&it.labels)).map(|it| it.id).collect();
        let points: Vec<_> = points.into_iter().filter(|it| over(&it.labels)).map(|it| it.id).collect();
        if machines.is_empty() && disks.is_empty() && points.is_empty() {
            return Ok(());
        }
        let service = self.clone();
        tokio::spawn(async move {
            let left = (machines.len(), disks.len(), points.len());
            for machine in &machines {
                service.remove(machine).await;
            }
            for disk in &disks {
                service.remove_disk(disk).await;
            }
            for point in &points {
                match service.client.point(point).remove().await {
                    Ok(_) | Err(virtax::Error::Missing(_)) => {}
                    Err(error) => eprintln!("the point {point} stays: {error}"),
                }
            }
            let (machines, disks, points) = left;
            println!("removed what an earlier service left: {machines} machines, {disks} disks, {points} points");
        });
        Ok(())
    }

    /// Whether there is such a fork of this program after all. Then it is known here from now on.
    async fn look_for(self: &Arc<Self>, id: &str, parent: &MachineId) -> Result<bool, Failure> {
        // Not by the machine that it was taken of, as the program may have been started again in this one.
        let points = self.client.points().list().label(LABEL, id).label(OF, parent.as_str()).await?;
        match points.iter().find(|it| !it.labels.contains_key(ENDED)) {
            Some(point) => self.adopt(id, point, parent).await.map(|()| true),
            None => Ok(false),
        }
    }

    /// Goes on with a fork that this service did not make.
    async fn adopt(self: &Arc<Self>, id: &str, point: &Point, parent: &MachineId) -> Result<(), Failure> {
        let label = |label: &str| point.labels.get(label).ok_or(format!("its point has no label {label}"));
        let address: IpAddr = label(PROGRAM)?.parse()?;
        let copies: u32 = label(COPIES)?.parse()?;
        let again = point.labels.get(AGAIN).map_or(Ok(0), |again| again.parse())?;
        // A copy that has no machine was done, or was not made yet. The program can tell: it has all that a copy
        // did before that copy's machine goes.
        let mut found: BTreeMap<_, _> = (1..copies).map(|it| (it, Copy { ended: true, ..Copy::default() })).collect();
        let mut left = Vec::new();
        for machine in self.client.machines().list().label(LABEL, id).label(OF, parent.as_str()).await? {
            match Labelled::read(&machine.labels)? {
                Some(copy) if matches!(machine.phase, Phase::Running | Phase::Paused) => {
                    let stays = if copy.stays { machine.on } else { None };
                    let latest = found.get(&copy.number).is_none_or(|it| it.machine.is_none() || it.life < copy.life);
                    if !latest {
                        left.push(machine.id);
                        continue;
                    }
                    let now = Copy { life: copy.life, machine: Some(machine.id), ended: false, stays };
                    left.extend(found.insert(copy.number, now).and_then(|earlier| earlier.machine));
                }
                _ => left.push(machine.id),
            }
        }
        let run = found.values().filter(|it| !it.ended).count();
        let state = match point.state {
            PointState::Ready => State::Forked,
            _ => State::Failed("Braid's service was started again while it kept the program's memory".into()),
        };
        let watched: Vec<_> =
            found.iter().filter_map(|(number, copy)| Some((*number, copy.machine.clone()?))).collect();
        let room = self.programs().entry(parent.clone()).or_default().room.clone().try_acquire_owned().ok();
        {
            let mut forks = self.forks();
            if forks.contains_key(id) {
                return Ok(());
            }
            let fork = Fork {
                parent: parent.clone(),
                address,
                state,
                point: Some(point.id.clone()),
                copies: found,
                room,
                heard: Instant::now(),
                guard: Some(self.guard(id, parent)),
                making: Vec::new(),
                again,
                adopted: true,
            };
            forks.insert(id.to_owned(), fork);
        }
        println!("fork {id}: goes on after the service was started again, with {run} of {} copies", copies - 1);
        for (number, machine) in watched {
            self.watch(id, number, machine);
        }
        let service = self.clone();
        tokio::spawn(async move {
            for machine in left {
                service.remove(&machine).await;
            }
        });
        Ok(())
    }

    /// Starts programs again whose workers are lost, from the points of their forks. One service does it for all: the
    /// first by name of the workers that are there.
    async fn look_after_others(self: Arc<Self>) {
        loop {
            sleep(LOOK).await;
            if let Err(error) = self.look_for_lost_programs().await {
                eprintln!("cannot look for lost programs just now: {error}");
            }
        }
    }

    /// The workers that take machines, and those that are lost.
    async fn there_and_lost(&self) -> Result<(Vec<NodeName>, HashSet<NodeName>), Failure> {
        let (mut there, mut lost) = (Vec::new(), HashSet::new());
        for member in self.client.nodes().await?.members {
            let Member::Worker(it) = member else { continue };
            if it.health != Health::Alive {
                lost.insert(it.name);
            } else if it.membership == Membership::Serving && it.placement == Placement::Included {
                there.push(it.name);
            }
        }
        Ok((there, lost))
    }

    async fn look_for_lost_programs(self: &Arc<Self>) -> Result<(), Failure> {
        let (there, lost) = self.there_and_lost().await?;
        if lost.is_empty() || there.iter().min_by_key(|it| it.as_str()) != Some(&self.here) {
            return Ok(());
        }
        let (points, machines) = tokio::try_join!(
            self.client.points().list().into_future(),
            self.client.machines().list().into_future(),
        )?;
        // This worker first, and the others in case it can't run the program.
        let mut on: Vec<_> = there.into_iter().filter(|it| *it != self.here).collect();
        on.insert(0, self.here.clone());
        let mut waking = JoinSet::new();
        for point in &points {
            let (Some(id), Some(of)) = (point.labels.get(LABEL), point.labels.get(OF)) else { continue };
            let may = point.labels.get(AGAIN).is_some_and(|again| again != "0");
            if !may || point.labels.contains_key(ENDED) || !matches!(point.state, PointState::Ready) {
                continue;
            }
            let is_lost = |it: &virtax::Machine| it.on.as_ref().is_some_and(|on| lost.contains(on));
            let Some(program) = machines.iter().find(|it| it.id.as_str() == of) else { continue };
            // Whoever stopped it wants it to be over.
            if !is_lost(program) || program.wanted == Phase::Stopped {
                continue;
            }
            // It is waking already, unless that worker is lost too.
            if machines.iter().any(|it| it.id != program.id && it.labels.get(WOKE_IN) == Some(id) && !is_lost(it)) {
                continue;
            }
            let (service, id, point, program, on) =
                (self.clone(), id.clone(), point.clone(), program.clone(), on.clone());
            waking.spawn(async move {
                eprintln!("fork {id}: the worker of its program is lost, so the program is started again");
                for (turn, worker) in on.iter().enumerate() {
                    let start = Instant::now();
                    let patience = if turn + 1 < on.len() { START_ELSEWHERE } else { START };
                    match service.start_again(&id, &point, &program, worker, patience).await {
                        Ok(it) => {
                            let after = start.elapsed().as_millis();
                            println!("fork {id}: its program woke in {it} on {worker} after {after} ms");
                            return;
                        }
                        Err(error) => eprintln!("fork {id}: its program can't be started again on {worker}: {error}"),
                    }
                }
            });
        }
        while waking.join_next().await.is_some() {}
        Ok(())
    }

    /// Makes a machine in which the program goes on from the point of its fork. It has the program's name and labels.
    async fn start_again(
        &self,
        id: &str,
        point: &Point,
        program: &virtax::Machine,
        on: &NodeName,
        patience: Duration,
    ) -> Result<MachineId, Failure> {
        self.has_room(1).await?;
        // These disks stay when the fork is over, as they are the program's from now on.
        let (boot, devices) = self.disks(&program.name, &[(WOKE_IN, id)], point).await?;
        let disks: Vec<DiskId> = devices.iter().filter_map(disk_of).chain([&boot]).cloned().collect();
        let mut asked = self.client.machines().create_from_point(&point.id, &boot).name(&program.name).on(on);
        for (key, value) in program.labels.iter().filter(|it| it.0 != WOKE_IN) {
            asked = asked.label(key, value);
        }
        asked = asked.label(WOKE_IN, id);
        for device in devices {
            asked = match device {
                Device::Net(net) => asked.net(net),
                Device::Block(block) => asked.block(block),
            };
        }
        let machine = match asked.await {
            Ok(machine) => machine.id,
            Err(error) => {
                for disk in &disks {
                    self.remove_disk(disk).await;
                }
                return Err(error.into());
            }
        };
        match self.runs(&machine, patience).await {
            Ok(_) => Ok(machine),
            Err(unable) => {
                self.remove(&machine).await;
                Err(unable.why.into())
            }
        }
    }

    /// Whether the caller is a program that woke in a machine of `start_again`, and may go on there.
    async fn wake(self: &Arc<Self>, id: &str, caller: &MachineId, address: IpAddr) -> Result<Woke, Failure> {
        if self.client.machine(caller).get().await?.labels.get(WOKE_IN).is_none_or(|it| it != id) {
            return Ok(Woke::No);
        }
        let points = self.client.points().list().label(LABEL, id).await?;
        let Some(point) = points.into_iter().find(|it| !it.labels.contains_key(ENDED)) else { return Ok(Woke::No) };
        let of = MachineId::from(point.labels.get(OF).ok_or("its point has no program")?.as_str());
        if of == *caller {
            self.adopt(id, &point, caller).await?;
            return Ok(Woke::Here);
        }
        // Asked once more, as that worker may be back by now, and the program with it.
        let (_, lost) = self.there_and_lost().await?;
        match self.client.machine(&of).get().await {
            Ok(before) if before.wanted != Phase::Stopped && before.on.as_ref().is_some_and(|on| lost.contains(on)) => {}
            Ok(_) => return Ok(Woke::Elsewhere),
            Err(virtax::Error::Missing(_)) => return Ok(Woke::Elsewhere),
            Err(error) => return Err(error.into()),
        }
        if !self.waking().insert(id.to_owned()) {
            return Err("the program is being told already".into());
        }
        // A task of its own, as an answer may only take so long.
        let (service, id, caller) = (self.clone(), id.to_owned(), caller.clone());
        tokio::spawn(async move {
            if let Err(error) = service.take_on(&id, &point, &of, &caller, address).await {
                eprintln!("fork {id}: its program can't go on yet: {error}");
            }
            service.waking().remove(&id);
        });
        Err("the program is being told".into())
    }

    /// From here on the fork is of the program in this machine, and all of its copies are made anew.
    async fn take_on(
        self: &Arc<Self>,
        id: &str,
        point: &Point,
        before: &MachineId,
        now: &MachineId,
        address: IpAddr,
    ) -> Result<(), Failure> {
        let label = |label: &str| point.labels.get(label).ok_or(format!("its point has no label {label}"));
        let copies: u32 = label(COPIES)?.parse()?;
        let again = label(AGAIN)?.parse::<u32>()?.saturating_sub(1);
        // This decides it. Whatever happens after this, a service that finds the point goes on with this program.
        let labels = [
            (LABEL, id.to_owned()),
            (OF, now.to_string()),
            (PROGRAM, address.to_string()),
            (COPIES, copies.to_string()),
            (AGAIN, again.to_string()),
        ];
        self.client.point(&point.id).update().labels(labels).await?;
        let room = self.programs().entry(now.clone()).or_default().room.clone().try_acquire_owned().ok();
        let fork = Fork {
            parent: now.clone(),
            address,
            state: State::Forked,
            point: Some(point.id.clone()),
            copies: BTreeMap::new(),
            room,
            heard: Instant::now(),
            guard: Some(self.guard(id, now)),
            making: Vec::new(),
            again,
            adopted: true,
        };
        self.forks().insert(id.to_owned(), fork);
        println!("fork {id}: its program goes on in {now}, and may be started again {again} times more");

        // virtax would start the first machine once more when its worker is back, with all that runs in it by itself.
        let stop = self.client.machine(before).stop().force().into_future();
        if !matches!(timeout(Duration::from_secs(5), stop).await, Ok(Ok(_))) {
            eprintln!("fork {id}: {before}, where its program was before, is not known to stop");
        }
        let (service, id_too, before, new) = (self.clone(), id.to_owned(), before.clone(), now.clone());
        // What is on the lost worker takes long.
        tokio::spawn(async move {
            service.left_by(&id_too, &before).await;
            // The program may have been started again before, on a worker that was lost as well.
            match service.client.machines().list().label(WOKE_IN, &id_too).await {
                Ok(earlier) => {
                    for machine in earlier.into_iter().filter(|it| it.id != new) {
                        service.remove(&machine.id).await;
                    }
                }
                Err(error) => eprintln!("fork {id_too}: cannot look for where its program was before: {error}"),
            }
        });

        let (service, point, now) = (self.clone(), point.clone(), now.clone());
        let making = tokio::spawn({
            let id = id.to_owned();
            async move {
                let made = service.all_copies(&id, copies, point, &now, address.to_string()).await;
                if let Err(error) = made {
                    service.fail(&id, &error);
                }
            }
        });
        self.with(id, |fork| fork.making.push(making));
        Ok(())
    }

    /// Removes the copies of a program that stay.
    async fn let_go(&self, parent: &MachineId) {
        let staying = self.programs().get_mut(parent).map(|it| std::mem::take(&mut it.staying)).unwrap_or_default();
        for machine in staying.into_values() {
            self.remove(&machine).await;
        }
    }

    /// Ends a copy's machine and removes it with its disks.
    async fn remove(&self, machine: &MachineId) {
        let mut why = String::new();
        // Asked before, as the machine can go while its disks can't yet, and nobody knows them then.
        let disks: Vec<DiskId> = match self.client.machine(machine).get().await {
            Ok(it) => it.shape.devices.into_iter().filter_map(|it| disk_of(&it).cloned()).collect(),
            Err(virtax::Error::Missing(_)) => return,
            Err(_) => Vec::new(),
        };
        for turn in 0..20 {
            let handle = self.client.machine(machine);
            let _ = timeout(STOP, handle.stop().force().wait().into_future()).await;
            match handle.remove().disks(RemoveDisks::All).await {
                Ok(_) => return,
                Err(virtax::Error::Missing(_)) => {
                    for disk in &disks {
                        self.remove_disk(disk).await;
                    }
                    return;
                }
                Err(error) => why = error.to_string(),
            }
            sleep(Duration::from_millis(50 * (turn + 1))).await;
        }
        eprintln!("the machine {machine} stays: {why}");
    }
}

fn disk_of(device: &Device) -> Option<&DiskId> {
    if let Device::Block(it) = device { Some(&it.disk) } else { None }
}

fn name(id: &str, (number, life): (u32, u32)) -> String {
    let again = if life > 0 { format!("-{life}") } else { String::new() };
    format!("braid-{number}-{}{again}", &id[..8])
}
