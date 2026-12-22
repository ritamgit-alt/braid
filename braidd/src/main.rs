//! Forks the machine that asks for it, tells every copy which one it is, and removes the copies.
//!
//! It runs on every worker as a virtax host service, so machines reach it at one address. A caller
//! sends one line on a connection of its own and gets one line back:
//!
//! | The program says | It hears |
//! |-|-|
//! | `fork ID COPIES` | `ok`, once the fork is under way |
//! | `who ID`   | `wait`, or `you NUMBER ADDRESS`: 0 is the program itself, and the address is its |
//! | `ended ID` | `ended` and the numbers of the copies whose machines are gone |
//! | `done ID`  | `ok`: a copy has nothing more to do, and the program has all it did |
//! | `lost ID`  | `ok`: a copy ends and could not tell the program, so its machine goes at once |
//! | `end ID`   | `ok`: the program is done with the fork, and all of it goes |
//! | `end ID well` | the same, and all copies are done, so some may stay for the next fork |
//!
//! or `no` and why. The program picks the ID, 32 hex digits. The machine can be frozen at any moment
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
//! A worker keeps the memory a machine was forked from for as long as it has such a machine, and brings it
//! from the pool again for the next one. So on every other worker one copy stays after a fork, paused, until
//! the next fork has copies there. Then only what the program wrote since has to come.

use std::collections::HashMap;
use std::error::Error;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{sleep, timeout};
use virtax::{
    Block, Client, Device, Health, MachineId, Member, Membership, Net, NodeName, Phase, Placement, PointId,
    PointState, RemoveDisks,
};

const PORT: u16 = 7077;
const MOST_COPIES: u32 = 64;
/// How many forks of one machine there may be at once, with those that are going. Copies take longer to
/// go than to come, so a program that forks over and over would fill the worker with them.
const AT_ONCE: usize = 2;
/// A fork that nobody ended is removed after this long.
const LONGEST: Duration = Duration::from_secs(60 * 60);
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
/// How long a copy may take to run once it is asked for.
const START: Duration = Duration::from_secs(60);
/// What the machines and disks of a fork are labelled with. The value is the fork's ID.
const LABEL: &str = "braid-fork";
/// A copy's machine has its number in this label, and the address of the program in the next.
const NUMBER: &str = "braid-number";
const PROGRAM: &str = "braid-program";
/// A copy that is not removed as soon as it is done has this one.
const STAYS: &str = "braid-stays";

type Failure = Box<dyn Error + Send + Sync>;

struct Fork {
    parent: MachineId,
    address: IpAddr,
    state: State,
    point: Option<PointId>,
    copies: HashMap<MachineId, Copy>,
    /// One of the machine's AT_ONCE. It is free again once all of the fork is gone.
    room: Option<OwnedSemaphorePermit>,
}

#[derive(Clone, PartialEq)]
enum State {
    /// The program's memory is not known to be kept yet, so an answer to the program could still
    /// end up in the copies' memory too.
    Capturing,
    Forked,
    Failed(String),
}

struct Copy {
    number: u32,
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
}

struct Service {
    client: Client,
    worker: tonic::transport::Channel,
    forks: Mutex<HashMap<String, Fork>>,
    /// The machines that have forks or had some a moment ago.
    programs: Mutex<HashMap<MachineId, Program>>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Failure> {
    let given = |name: &str| std::env::args().find_map(|it| it.strip_prefix(name).map(str::to_owned));
    let listen: IpAddr = given("--listen=").ok_or("no --listen=")?.parse()?;
    let socket = given("--worker=").ok_or("no --worker=")?;
    let worker = tonic::transport::Endpoint::from_static("http://worker").connect_with_connector_lazy(
        tower::service_fn(move |_| {
            let socket = socket.clone();
            async move { UnixStream::connect(socket).await.map(hyper_util::rt::TokioIo::new) }
        }),
    );
    // From VIRTAX_API and VIRTAX_API_KEY, which the cluster's file sets.
    let client = Client::from_env().await?;
    let service = Arc::new(Service { client, worker, forks: Mutex::default(), programs: Mutex::default() });
    let listener = TcpListener::bind((listen, PORT)).await?;
    println!("braidd listens on {listen}:{PORT}");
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
    fn forks(&self) -> MutexGuard<'_, HashMap<String, Fork>> {
        self.forks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn programs(&self) -> MutexGuard<'_, HashMap<MachineId, Program>> {
        self.programs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn serve(self: Arc<Self>, mut stream: TcpStream, caller: SocketAddr) -> Result<(), Failure> {
        let mut line = String::new();
        let (read, mut write) = stream.split();
        BufReader::new(read.take(100)).read_line(&mut line).await?;
        let answer = match self.answer(line.trim_end(), caller.ip()).await {
            Ok(answer) => answer,
            Err(error) => format!("no {}", error.to_string().replace('\n', " ")),
        };
        write.write_all(format!("{answer}\n").as_bytes()).await?;
        Ok(())
    }

    async fn answer(self: &Arc<Self>, line: &str, address: IpAddr) -> Result<String, Failure> {
        let words: Vec<&str> = line.split(' ').collect();
        let (what, id) = match words[..] {
            [what, id, ..] if id.len() == 32 && id.bytes().all(|it| it.is_ascii_hexdigit()) => (what, id),
            _ => return Err("there is no such question".into()),
        };
        let caller = self.who_is(address).await?;
        let its_own = self.forks().get(id).is_some_and(|fork| fork.parent == caller);
        if !its_own {
            let copy = match self.labelled(&caller).await {
                Ok(copy) => copy,
                // A copy has to know, so it asks again.
                Err(error) if what == "who" => {
                    eprintln!("fork {id}: cannot look up {caller}: {error}");
                    return Ok("wait".into());
                }
                Err(error) => return Err(error),
            };
            return match (what, copy) {
                ("fork", Some(_)) => Err("a copy can't fork".into()),
                ("fork", None) => {
                    let copies = words.get(2).ok_or("how many copies?")?.parse()?;
                    self.fork(id, copies, caller, address)
                }
                ("who", Some(copy)) if copy.fork == id => Ok(format!("you {} {}", copy.number, copy.program)),
                // It stays until the program is done with the fork.
                ("done", Some(copy)) if copy.fork == id && copy.stays => Ok("ok".into()),
                ("done" | "lost", Some(copy)) if copy.fork == id => {
                    let service = self.clone();
                    tokio::spawn(async move { service.remove(&caller).await });
                    Ok("ok".into())
                }
                // Ended already, and that is what the program wants.
                ("end", None) => Ok("ok".into()),
                ("who" | "ended", _) => Err("there is no such fork".into()),
                _ => Err("that is not for you to ask".into()),
            };
        }

        let mut forks = self.forks();
        let fork = forks.get(id).ok_or("there is no such fork")?;
        match (what, &fork.state) {
            // It did not hear the answer, and asks again.
            ("fork", _) => Ok("ok".into()),
            ("end", _) => {
                if let Some(fork) = forks.remove(id) {
                    tokio::spawn(self.clone().clean(id.into(), fork, words.get(2) == Some(&"well")));
                }
                Ok("ok".into())
            }
            ("who" | "ended", State::Failed(why)) => Err(why.clone().into()),
            ("who", State::Capturing) => Ok("wait".into()),
            ("who", State::Forked) => Ok(format!("you 0 {}", fork.address)),
            ("ended", _) => {
                let ended = fork.copies.values().filter(|copy| copy.ended);
                Ok(ended.fold("ended".into(), |all, copy| format!("{all} {}", copy.number)))
            }
            _ => Err("that is not for you to ask".into()),
        }
    }

    /// Which copy of which fork the machine is, if it is one.
    async fn labelled(&self, machine: &MachineId) -> Result<Option<Labelled>, Failure> {
        let labels = self.client.machine(machine).get().await?.labels;
        let of = |label: &str| labels.get(label).cloned().ok_or(format!("the machine has no label {label}"));
        if !labels.contains_key(LABEL) {
            return Ok(None);
        }
        Ok(Some(Labelled { fork: of(LABEL)?, number: of(NUMBER)?.parse()?, program: of(PROGRAM)?, stays: labels.contains_key(STAYS) }))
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

    fn fork(self: &Arc<Self>, id: &str, copies: u32, parent: MachineId, address: IpAddr) -> Result<String, Failure> {
        if !(2..=MOST_COPIES).contains(&copies) {
            return Err(format!("a fork has 2 to {MOST_COPIES} copies").into());
        }
        let mut forks = self.forks();
        if let Some(fork) = forks.get(id) {
            // It asked twice, and the first is quicker by now.
            return if fork.parent == parent { Ok("ok".into()) } else { Err("this ID is taken".into()) };
        }
        if forks.values().any(|fork| fork.parent == parent) {
            return Err("this machine is being forked already".into());
        }
        let fork = Fork { parent, address, state: State::Capturing, point: None, copies: HashMap::new(), room: None };
        forks.insert(id.into(), fork);
        let (service, id) = (self.clone(), id.to_owned());
        tokio::spawn(async move {
            if let Err(error) = service.clone().make(&id, copies).await {
                eprintln!("fork {id}: {error}");
                if let Some(fork) = service.forks().get_mut(&id) {
                    fork.state = State::Failed(error.to_string());
                }
            }
            sleep(LONGEST).await;
            let left = service.forks().remove(&id);
            if let Some(fork) = left {
                eprintln!("fork {id}: nobody ended it");
                service.clean(id, fork, false).await;
            }
        });
        Ok("ok".into())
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

    async fn make(self: Arc<Self>, id: &str, copies: u32) -> Result<(), Failure> {
        let ended = || Failure::from("the fork was ended");
        let (parent, address) = {
            let forks = self.forks();
            let fork = forks.get(id).ok_or_else(ended)?;
            (fork.parent.clone(), fork.address.to_string())
        };
        let room = self.programs().entry(parent.clone()).or_default().room.clone();
        let room = room.acquire_owned().await?;
        self.forks().get_mut(id).ok_or_else(ended)?.room = Some(room);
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
        let point = self.client.machine(&parent).capture().name(format!("braid {id}")).label(LABEL, id).await?;
        // Known at once, so that it is removed whatever happens next.
        let known = self.forks().get_mut(id).map(|fork| fork.point = Some(point.id.clone())).is_some();
        if !known {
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
        self.forks().get_mut(id).ok_or_else(ended)?.state = State::Forked;
        println!("fork {id}: the point was ready after {} ms", start.elapsed().as_millis());

        let point = Arc::new(point);
        let mut making = tokio::task::JoinSet::new();
        for (number, place) in (1..copies).zip(self.places(&parent, copies - 1).await?) {
            let (service, id, point, address) = (self.clone(), id.to_owned(), point.clone(), address.clone());
            making.spawn(async move { service.copy(&id, number, &point, &address, place).await });
        }
        while let Some(made) = making.join_next().await {
            made??;
        }
        println!("fork {id}: all copies ran after {} ms", start.elapsed().as_millis());
        Ok(())
    }

    /// Where the copies go. virtax would count the copies that stay, so this is not left to it: each goes to
    /// the worker that has the most processors for every machine of this fork, the program's own among them.
    async fn places(&self, parent: &MachineId, copies: u32) -> Result<Vec<Place>, Failure> {
        let program = self.client.machine(parent);
        let (program, nodes) = tokio::try_join!(program.get(), self.client.nodes())?;
        let workers = nodes.members.into_iter().filter_map(|member| match member {
            Member::Worker(it)
                if it.membership == Membership::Serving
                    && it.placement == Placement::Included
                    && it.health == Health::Alive =>
            {
                Some((it.name, u64::from(it.cpus.unwrap_or(1).max(1))))
            }
            _ => None,
        });
        Ok(spread(workers.collect(), program.on.as_ref(), copies))
    }

    /// Makes one copy of the machine, and watches it from then on.
    async fn copy(
        self: Arc<Self>,
        id: &str,
        number: u32,
        point: &virtax::Point,
        program: &str,
        place: Place,
    ) -> Result<(), Failure> {
        let name = format!("braid-{number}-{}", &id[..8]);
        let start = Instant::now();
        let mut boot = None;
        let mut devices = Vec::new();
        for device in &point.shape.devices {
            match device {
                Device::Net(net) => {
                    devices.push(Device::Net(Net::new(&net.name, net.network.clone()).egress(net.egress.clone())));
                }
                Device::Block(block) => {
                    let frozen = point.disk(&block.name).ok_or("a disk of the machine is not in its point")?;
                    let disk = self.client.disk(frozen).copy().name(&name).label(LABEL, id).wait().await?;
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
        let boot = boot.ok_or("the machine has no boot disk")?;
        let ask = |on: Option<&NodeName>| {
            let mut asked = self
                .client
                .machines()
                .create_from_point(&point.id, &boot)
                .name(&name)
                .label(LABEL, id)
                .label(NUMBER, number.to_string())
                .label(PROGRAM, program);
            if place.stays {
                asked = asked.label(STAYS, "yes");
            }
            if let Some(on) = on {
                asked = asked.on(on.clone());
            }
            devices.iter().cloned().fold(asked, |asked, device| match device {
                Device::Net(net) => asked.net(net),
                Device::Block(block) => asked.block(block),
            })
        };
        let disks = start.elapsed().as_millis();
        let machine = match ask(place.on.as_ref()).await {
            // Other programs may have filled that worker. virtax knows which one has room.
            Err(virtax::Error::Exhausted(_)) if place.on.is_some() => ask(None).await?,
            made => made?,
        }
        .id;
        let made = start.elapsed().as_millis();
        // Known at once, so that it is removed whatever happens next.
        let known = self
            .forks()
            .get_mut(id)
            .map(|fork| fork.copies.insert(machine.clone(), Copy { number, ended: false, stays: None }))
            .is_some();
        if !known {
            self.remove(&machine).await;
            return Ok(());
        }
        let handle = self.client.machine(&machine);
        let runs = timeout(START, handle.until(Phase::Running)).await;
        if let Ok(Ok(runs)) = runs {
            // It may have been put on another worker than it was asked to be.
            if place.stays
                && runs.on == place.on
                && let Some(copy) = self.forks().get_mut(id).and_then(|fork| fork.copies.get_mut(&machine))
            {
                copy.stays = place.on.clone();
            }
            println!(
                "fork {id}: copy {number} on {}: disks after {disks} ms, made after {made} ms, ran after {} ms",
                runs.on.map(|on| on.to_string()).unwrap_or_default(),
                start.elapsed().as_millis()
            );
            // It ends here when the machine stops, and also when it is removed.
            let service = self.clone();
            let id = id.to_owned();
            tokio::spawn(async move {
                let _ = service.client.machine(&machine).until(Phase::Stopped).await;
                service.ended(&id, &machine);
            });
            return Ok(());
        }
        eprintln!("fork {id}: copy {number} did not start");
        self.ended(id, &machine);
        Ok(())
    }

    fn ended(&self, id: &str, machine: &MachineId) {
        if let Some(copy) = self.forks().get_mut(id).and_then(|fork| fork.copies.get_mut(machine)) {
            copy.ended = true;
        }
    }

    async fn clean(self: Arc<Self>, id: String, fork: Fork, well: bool) {
        let start = Instant::now();
        let may_stay = well && self.programs().get(&fork.parent).is_some_and(|it| it.forks < MOST_WITH_STAYING);
        let mut going = tokio::task::JoinSet::new();
        for (machine, copy) in fork.copies {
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
        if let Some(point) = fork.point
            && let Err(error) = self.client.point(&point).remove().await
        {
            eprintln!("fork {id}: its point stays: {error}");
        }
        println!("fork {id}: gone {} ms after it ended", start.elapsed().as_millis());
        drop(fork.room);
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
        for turn in 0..20 {
            let handle = self.client.machine(machine);
            let _ = timeout(START, handle.stop().force().wait().into_future()).await;
            match handle.remove().disks(RemoveDisks::All).await {
                Ok(_) | Err(virtax::Error::Missing(_)) => return,
                Err(error) => why = error.to_string(),
            }
            sleep(Duration::from_millis(50 * (turn + 1))).await;
        }
        eprintln!("the machine {machine} stays: {why}");
    }
}

/// Where a copy goes.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    /// Any worker, if this is not known.
    on: Option<NodeName>,
    /// Whether it is the one that stays there.
    stays: bool,
}

/// Spreads the copies over the workers, each with its number of processors. The program itself is on `home`.
fn spread(workers: Vec<(NodeName, u64)>, home: Option<&NodeName>, copies: u32) -> Vec<Place> {
    let mut machines: Vec<u64> = workers.iter().map(|(name, _)| u64::from(Some(name) == home)).collect();
    (0..copies)
        .map(|_| {
            // The fewest machines for each processor, as whole numbers. Of equals the first.
            let best = (0..workers.len()).min_by(|&a, &b| {
                ((machines[a] + 1) * workers[b].1).cmp(&((machines[b] + 1) * workers[a].1))
            });
            let Some(best) = best else { return Place { on: None, stays: false } };
            machines[best] += 1;
            let name = &workers[best].0;
            Place { on: Some(name.clone()), stays: machines[best] == 1 }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(workers: &[(&str, u64)], home: &str, copies: u32) -> Vec<String> {
        let workers = workers.iter().map(|(name, cpus)| (NodeName::from(name.to_string()), *cpus)).collect();
        spread(workers, Some(&NodeName::from(home.to_string())), copies)
            .into_iter()
            .map(|it| format!("{}{}", it.on.map(String::from).unwrap_or_default(), if it.stays { "*" } else { "" }))
            .collect()
    }

    #[test]
    fn copies_go_where_most_processors_are_free() {
        assert_eq!(places(&[("a", 2), ("b", 2), ("c", 2)], "a", 2), ["b*", "c*"]);
        assert_eq!(places(&[("a", 2), ("b", 2), ("c", 2)], "a", 5), ["b*", "c*", "a", "b", "c"]);
        assert_eq!(places(&[("a", 2), ("b", 6)], "a", 6), ["b*", "b", "b", "b", "b", "a"]);
    }

    #[test]
    fn on_the_programs_own_worker_no_copy_stays() {
        assert_eq!(places(&[("a", 4)], "a", 3), ["a", "a", "a"]);
        // It may take no more machines, and still the program is there.
        assert_eq!(places(&[("b", 2)], "a", 2), ["b*", "b"]);
        assert_eq!(places(&[], "a", 2), ["", ""]);
    }
}
