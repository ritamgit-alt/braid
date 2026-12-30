//! What becomes of a fork when workers are lost, tested with a cluster in memory: it answers virtax's own API as far
//! as the service uses it. Every test has a cluster of its own, which the server knows by the API key.
//!
//! A machine on a lost worker keeps its phase and stops only once that worker is back, as virtax says of a worker that
//! fails. It can be removed, but the worker has not let go of its disks before it is back, as seen with 0.1.27. The
//! real thing is tested by `infra/test-gone`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};

use tokio::runtime::Runtime;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};
use virtax_cluster_proto::hosted_server::{Hosted, HostedServer};
use virtax_cluster_proto::{self as proto, Placed, WhoIsRequest};
use virtax_control_api::cluster::event::What;
use virtax_control_api::{cluster, disk, machine, point};
use virtax_machine::proto::{self as model, Phase};

use super::*;

type Answer<T> = Result<Response<T>, Status>;

struct State {
    /// The workers, and whether each is alive.
    workers: BTreeMap<String, bool>,
    /// Those that can never run a machine that was made from a point.
    refusing: HashSet<String>,
    machines: BTreeMap<String, Placed>,
    addresses: HashMap<String, IpAddr>,
    disks: BTreeMap<String, model::Disk>,
    /// The lost workers that have not let go of disks.
    held: HashMap<String, String>,
    points: BTreeMap<String, model::Point>,
    events: broadcast::Sender<cluster::Event>,
    at: u64,
}

type Shared = Arc<Mutex<State>>;

static CLUSTERS: LazyLock<Mutex<HashMap<String, Shared>>> = LazyLock::new(|| {
    let (tell, ready) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        Runtime::new().unwrap().block_on(async {
            let at = (Ipv4Addr::LOCALHOST, virtax_control_api::PORT);
            let listener = TcpListener::bind(at).await.expect("the port of virtax's API is free");
            tell.send(()).unwrap();
            tonic::transport::Server::builder()
                .add_service(cluster::cluster_server::ClusterServer::new(Fake))
                .add_service(machine::machine_server::MachineServer::new(Fake))
                .add_service(point::point_server::PointServer::new(Fake))
                .add_service(disk::disk_server::DiskServer::new(Fake))
                .add_service(HostedServer::new(Fake))
                .serve_with_incoming(tonic::transport::server::TcpIncoming::from(listener))
                .await
                .unwrap();
        });
    });
    ready.recv().unwrap();
    Mutex::default()
});
static NEXT: AtomicU32 = AtomicU32::new(1);

fn next() -> u32 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn locked(shared: &Shared) -> MutexGuard<'_, State> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn of<T>(request: &Request<T>) -> Result<Shared, Status> {
    let key = virtax_control_api::proof::carried(request.metadata()).ok_or(Status::unauthenticated("no key"))?;
    CLUSTERS.lock().unwrap().get(key).cloned().ok_or(Status::unauthenticated("no such key"))
}

fn fits(labels: &HashMap<String, String>, matching: Option<&model::Matching>) -> bool {
    matching.is_none_or(|it| it.labels.iter().all(|(key, value)| labels.get(key) == Some(value)))
}

impl State {
    fn say(&mut self, id: &str) {
        self.at += 1;
        let what = What::Changed(cluster::Changed { id: id.to_owned(), ..Default::default() });
        let _ = self.events.send(cluster::Event { at: self.at, what: Some(what), ..Default::default() });
    }

    fn machine(&self, id: &str) -> Result<&Placed, Status> {
        self.machines.get(id).ok_or(Status::not_found("no such machine"))
    }

    fn is_alive(&self, worker: Option<&String>) -> bool {
        worker.is_none_or(|it| self.workers[it])
    }

    /// Each living worker brings its machines to where they are wanted.
    fn settle(&mut self) {
        let mut changed = Vec::new();
        self.held.retain(|_, on| !self.workers[on]);
        for (id, it) in &mut self.machines {
            let Some(on) = it.on.clone().filter(|on| self.workers[on]) else { continue };
            if it.phase == it.wanted {
                continue;
            }
            if it.wanted() == Phase::Running && self.refusing.contains(&on) && it.from.is_some() {
                if it.waiting.is_none() {
                    it.waiting = Some(format!("the machine {REFUSED}"));
                    changed.push(id.clone());
                }
                continue;
            }
            it.phase = it.wanted;
            if it.phase() == Phase::Stopped {
                it.on = None;
            }
            changed.push(id.clone());
        }
        for id in changed {
            self.say(&id);
        }
    }
}

/// After a moment, as nothing happens at once.
fn soon(shared: &Shared, what: impl FnOnce(&mut State) + Send + 'static) {
    let shared = shared.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        what(&mut locked(&shared));
    });
}

struct Fake;

#[tonic::async_trait]
impl cluster::cluster_server::Cluster for Fake {
    async fn nodes(&self, request: Request<cluster::NodesRequest>) -> Answer<cluster::NodesAnswer> {
        let shared = of(&request)?;
        let member = |(name, alive): (&String, &bool)| proto::Member {
            node: Some(proto::Learner {
                kind: Some(proto::learner::Kind::Worker(proto::Worker { name: name.clone(), at: String::new() })),
            }),
            health: if *alive { proto::Health::Alive } else { proto::Health::Dead }.into(),
            cpus: Some(4),
            ..Default::default()
        };
        let members = locked(&shared).workers.iter().map(member).collect();
        Ok(Response::new(cluster::NodesAnswer { members, ..Default::default() }))
    }

    async fn pool(&self, _: Request<cluster::PoolRequest>) -> Answer<cluster::PoolAnswer> {
        let volume = cluster::PoolVolumeSeen { size: 64 << 30, ..Default::default() };
        Ok(Response::new(cluster::PoolAnswer { volumes: vec![volume], reserve: 0 }))
    }

    async fn events(&self, request: Request<cluster::EventsRequest>) -> Answer<BoxStream<cluster::Event>> {
        let mut events = locked(&of(&request)?).events.subscribe();
        let (tell, told) = mpsc::channel(64);
        tokio::spawn(async move {
            while let Ok(event) = events.recv().await {
                if tell.send(Ok(event)).await.is_err() {
                    return;
                }
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(told))))
    }
}

#[tonic::async_trait]
impl machine::machine_server::Machine for Fake {
    async fn create(&self, request: Request<machine::CreateRequest>) -> Answer<Placed> {
        let shared = of(&request)?;
        let asked = request.into_inner();
        let mut state = locked(&shared);
        let Some(model::start::From::Point(from)) = asked.start.and_then(|it| it.from) else {
            return Err(Status::invalid_argument("only from points"));
        };
        let point = state.points.get(&from.point).ok_or(Status::not_found("no such point"))?.clone();
        if !state.disks.contains_key(&from.disk) {
            return Err(Status::not_found("no such disk"));
        }
        let mut shape = point.shape.unwrap_or_default();
        shape.devices.retain(|it| matches!(&it.kind, Some(model::device::Kind::Block(it)) if it.name == "boot"));
        if let Some(model::device::Kind::Block(boot)) = &mut shape.devices[0].kind {
            boot.disk = from.disk;
        }
        shape.devices.extend(asked.devices);
        let described = asked.described.unwrap_or_default();
        let placed = Placed {
            id: format!("mch_{}", next()),
            name: described.name.unwrap_or_default(),
            labels: described.labels.unwrap_or_default().labels,
            shape: Some(shape),
            on: asked.on,
            phase: Phase::Stopped.into(),
            wanted: Phase::Running.into(),
            from: Some(from.point),
            ..Default::default()
        };
        state.add(placed.clone());
        soon(&shared, State::settle);
        Ok(Response::new(placed))
    }

    async fn get(&self, request: Request<machine::GetRequest>) -> Answer<Placed> {
        let shared = of(&request)?;
        let found = locked(&shared).machine(&request.into_inner().machine)?.clone();
        Ok(Response::new(found))
    }

    async fn list(&self, request: Request<machine::ListRequest>) -> Answer<machine::ListAnswer> {
        let shared = of(&request)?;
        let matching = request.into_inner().matching;
        let state = locked(&shared);
        let machines = state.machines.values().filter(|it| fits(&it.labels, matching.as_ref())).cloned().collect();
        Ok(Response::new(machine::ListAnswer { machines }))
    }

    async fn stop(&self, request: Request<machine::StopRequest>) -> Answer<proto::Wanted> {
        self.want(&of(&request)?, request.into_inner().machine, Phase::Stopped)
    }

    async fn pause(&self, request: Request<machine::PauseRequest>) -> Answer<proto::Wanted> {
        self.want(&of(&request)?, request.into_inner().machine, Phase::Paused)
    }

    async fn remove(&self, request: Request<machine::RemoveRequest>) -> Answer<machine::RemoveAnswer> {
        let shared = of(&request)?;
        let id = request.into_inner().machine;
        let mut state = locked(&shared);
        let it = state.machine(&id)?;
        let lost = it.on.clone().filter(|on| !state.workers[on]);
        if it.wanted() != Phase::Stopped || (it.phase() != Phase::Stopped && lost.is_none()) {
            return Err(Status::failed_precondition("the machine is not stopped"));
        }
        let left = it.shape.iter().flat_map(|it| &it.devices).filter_map(|it| match &it.kind {
            Some(model::device::Kind::Block(it)) => Some(it.disk.clone()),
            _ => None,
        });
        let left: Vec<_> = left.collect();
        for (disk, on) in left.iter().zip(lost.iter().cycle()) {
            state.held.insert(disk.clone(), on.clone());
        }
        state.machines.remove(&id);
        state.at += 1;
        let gone = What::MachineRemoved(cluster::MachineRemoved { machine: id.clone() });
        let event = cluster::Event { at: state.at, what: Some(gone), ..Default::default() };
        let _ = state.events.send(event);
        Ok(Response::new(machine::RemoveAnswer { removed: id, left }))
    }

    async fn capture(&self, request: Request<machine::CaptureRequest>) -> Answer<model::Point> {
        let shared = of(&request)?;
        let asked = request.into_inner();
        let mut state = locked(&shared);
        let shape = state.machine(&asked.machine)?.shape.clone();
        let described = asked.described.unwrap_or_default();
        let mut disks = Vec::new();
        for device in shape.iter().flat_map(|it| &it.devices) {
            if let Some(model::device::Kind::Block(block)) = &device.kind {
                disks.push(model::PointDisk { name: block.name.clone(), disk: state.disk(HashMap::new(), true) });
            }
        }
        let point = model::Point {
            id: format!("pnt_{}", next()),
            of: asked.machine,
            shape,
            disks,
            name: described.name.unwrap_or_default(),
            labels: described.labels.unwrap_or_default().labels,
            ..Default::default()
        };
        let id = point.id.clone();
        state.points.insert(id.clone(), point.clone());
        soon(&shared, move |state| {
            if let Some(it) = state.points.get_mut(&id) {
                it.ready = true;
            }
        });
        Ok(Response::new(point))
    }
}

impl Fake {
    fn want(&self, shared: &Shared, id: String, phase: Phase) -> Answer<proto::Wanted> {
        let mut state = locked(shared);
        state.machine(&id)?;
        state.machines.get_mut(&id).unwrap().set_wanted(phase);
        state.say(&id);
        soon(shared, State::settle);
        Ok(Response::new(proto::Wanted { machine: id, wanted: phase.into(), gently: None }))
    }
}

impl State {
    fn add(&mut self, placed: Placed) {
        let number = next();
        let address = IpAddr::from([10, 0, (number >> 8) as u8, number as u8]);
        self.addresses.insert(placed.id.clone(), address);
        self.machines.insert(placed.id.clone(), placed);
    }

    fn disk(&mut self, labels: HashMap<String, String>, frozen: bool) -> String {
        let id = format!("dsk_{}", next());
        let disk = model::Disk { id: id.clone(), ready: true, frozen, labels, ..Default::default() };
        self.disks.insert(id.clone(), disk);
        id
    }
}

#[tonic::async_trait]
impl point::point_server::Point for Fake {
    async fn get(&self, request: Request<point::GetRequest>) -> Answer<model::Point> {
        let shared = of(&request)?;
        let found = locked(&shared).points.get(&request.into_inner().point).cloned();
        found.map(Response::new).ok_or(Status::not_found("no such point"))
    }

    async fn list(&self, request: Request<point::ListRequest>) -> Answer<point::ListAnswer> {
        let shared = of(&request)?;
        let asked = request.into_inner();
        let state = locked(&shared);
        let points = state.points.values().filter(|it| fits(&it.labels, asked.matching.as_ref()));
        let points = points.filter(|it| asked.of.as_ref().is_none_or(|of| it.of == *of)).cloned().collect();
        Ok(Response::new(point::ListAnswer { points }))
    }

    async fn update(&self, request: Request<point::UpdateRequest>) -> Answer<model::Point> {
        let shared = of(&request)?;
        let asked = request.into_inner();
        let mut state = locked(&shared);
        let point = state.points.get_mut(&asked.point).ok_or(Status::not_found("no such point"))?;
        if let Some(labels) = asked.described.and_then(|it| it.labels) {
            point.labels = labels.labels;
        }
        Ok(Response::new(point.clone()))
    }

    async fn ready(&self, request: Request<point::ReadyRequest>) -> Answer<model::Point> {
        let shared = of(&request)?;
        let id = request.into_inner().point;
        loop {
            match locked(&shared).points.get(&id) {
                Some(it) if it.ready => return Ok(Response::new(it.clone())),
                Some(_) => {}
                None => return Err(Status::not_found("no such point")),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn remove(&self, request: Request<point::RemoveRequest>) -> Answer<point::RemoveAnswer> {
        let shared = of(&request)?;
        let id = request.into_inner().point;
        let mut state = locked(&shared);
        let gone = state.points.remove(&id).ok_or(Status::not_found("no such point"))?;
        for disk in gone.disks {
            state.disks.remove(&disk.disk);
        }
        Ok(Response::new(point::RemoveAnswer { removed: id }))
    }
}

#[tonic::async_trait]
impl disk::disk_server::Disk for Fake {
    async fn copy(&self, request: Request<disk::CopyRequest>) -> Answer<model::Disk> {
        let shared = of(&request)?;
        let asked = request.into_inner();
        let mut state = locked(&shared);
        if !state.disks.contains_key(&asked.disk) {
            return Err(Status::not_found("no such disk"));
        }
        let labels = asked.described.and_then(|it| it.labels).unwrap_or_default().labels;
        let id = state.disk(labels, false);
        Ok(Response::new(state.disks[&id].clone()))
    }

    async fn ready(&self, request: Request<disk::ReadyRequest>) -> Answer<model::Disk> {
        let shared = of(&request)?;
        let found = locked(&shared).disks.get(&request.into_inner().disk).cloned();
        found.map(Response::new).ok_or(Status::not_found("no such disk"))
    }

    async fn get(&self, request: Request<disk::GetRequest>) -> Answer<model::Disk> {
        let shared = of(&request)?;
        let found = locked(&shared).disks.get(&request.into_inner().disk).cloned();
        found.map(Response::new).ok_or(Status::not_found("no such disk"))
    }

    async fn list(&self, request: Request<disk::ListRequest>) -> Answer<disk::ListAnswer> {
        let shared = of(&request)?;
        let matching = request.into_inner().matching;
        let state = locked(&shared);
        let disks = state.disks.values().filter(|it| fits(&it.labels, matching.as_ref())).cloned().collect();
        Ok(Response::new(disk::ListAnswer { disks }))
    }

    async fn remove(&self, request: Request<disk::RemoveRequest>) -> Answer<disk::RemoveAnswer> {
        let shared = of(&request)?;
        let id = request.into_inner().disk;
        let mut state = locked(&shared);
        if state.held.contains_key(&id) {
            return Err(Status::failed_precondition("another worker has not let the disk go yet"));
        }
        let removed = state.disks.remove(&id).map(|it| it.id);
        removed.map(|removed| Response::new(disk::RemoveAnswer { removed })).ok_or(Status::not_found("no such disk"))
    }
}

#[tonic::async_trait]
impl Hosted for Fake {
    async fn who_is(&self, request: Request<WhoIsRequest>) -> Answer<Placed> {
        let address: IpAddr = request.into_inner().address.parse().unwrap();
        for shared in CLUSTERS.lock().unwrap().values() {
            let state = locked(shared);
            if let Some((id, _)) = state.addresses.iter().find(|it| *it.1 == address) {
                return state.machine(id).cloned().map(Response::new);
            }
        }
        Err(Status::not_found("nobody has this address"))
    }
}

/// A cluster, and the service on each of its workers. Each has a runtime of its own, so that it can be lost.
struct World {
    key: String,
    shared: Shared,
    services: BTreeMap<String, (Runtime, Arc<Service>)>,
}

const ID: &str = "0123456789abcdef0123456789abcdef";

impl World {
    /// Workers a, b and so on, and the program's machine on one of them.
    fn new(workers: &[&str], home: &str) -> (Self, String) {
        let key = format!("key{}", next());
        let mut state = State {
            workers: workers.iter().map(|it| (it.to_string(), true)).collect(),
            refusing: HashSet::new(),
            machines: BTreeMap::new(),
            addresses: HashMap::new(),
            disks: BTreeMap::new(),
            held: HashMap::new(),
            points: BTreeMap::new(),
            events: broadcast::channel(4096).0,
            at: 0,
        };
        let block = |name: &str, disk| {
            let block = model::BlockDevice { name: name.into(), disk, mount_at: None };
            model::Device { kind: Some(model::device::Kind::Block(block)) }
        };
        let net = model::NetDevice {
            name: "eth0".into(),
            network: "net_1".into(),
            egress: Some(model::Egress { egress: Some(model::egress::Egress::Everything(true)) }),
            ..Default::default()
        };
        let net = model::Device { kind: Some(model::device::Kind::Net(net)) };
        let (boot, data) = (state.disk(HashMap::new(), false), state.disk(HashMap::new(), false));
        let devices = vec![block("boot", boot), net, block("data", data)];
        let program = Placed {
            id: format!("mch_{}", next()),
            name: "program".into(),
            labels: HashMap::from([("app".into(), "mine".into())]),
            shape: Some(model::Shape { cpus: 1, memory: 1 << 29, devices, ..Default::default() }),
            on: Some(home.into()),
            phase: Phase::Running.into(),
            wanted: Phase::Running.into(),
            ..Default::default()
        };
        let id = program.id.clone();
        state.add(program);
        let shared = Arc::new(Mutex::new(state));
        CLUSTERS.lock().unwrap().insert(key.clone(), shared.clone());
        let mut world = Self { key, shared, services: BTreeMap::new() };
        for worker in workers {
            world.serve(worker);
        }
        (world, id)
    }

    /// Starts the service on the worker.
    fn serve(&mut self, worker: &str) {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let (key, here) = (self.key.clone(), NodeName::from(worker));
        let service = runtime.block_on(async move {
            let made = tokio::spawn(async move {
                let api = Ipv4Addr::LOCALHOST.to_string().parse::<virtax::Api>().unwrap();
                let client = Client::connect(&api, key.parse::<virtax::ApiKey>().unwrap()).await.unwrap();
                let at = format!("http://127.0.0.1:{}", virtax_control_api::PORT);
                let worker = tonic::transport::Endpoint::from_shared(at).unwrap().connect_lazy();
                let service = Arc::new(Service::new(client, worker, 63, here));
                service.take_over(&service.here).await.unwrap();
                tokio::spawn(service.clone().look_after_others());
                service
            });
            made.await.unwrap()
        });
        self.services.insert(worker.into(), (runtime, service));
    }

    /// The service on the worker is no more, whatever it was doing.
    fn crash(&mut self, worker: &str) {
        let (runtime, _) = self.services.remove(worker).unwrap();
        runtime.shutdown_background();
    }

    fn lose(&mut self, worker: &str) {
        self.crash(worker);
        self.health(worker, false);
    }

    fn health(&self, worker: &str, alive: bool) {
        let mut state = locked(&self.shared);
        *state.workers.get_mut(worker).unwrap() = alive;
        state.settle();
    }

    /// What a program in the machine hears from the service on that machine's worker.
    fn ask(&self, machine: &str, line: &str) -> String {
        let (address, on) = {
            let state = locked(&self.shared);
            (state.addresses[machine], state.machines[machine].on.clone().unwrap())
        };
        let (runtime, service) = &self.services[&on];
        let (service, line) = (service.clone(), line.to_owned());
        runtime
            .block_on(runtime.spawn(async move { service.answer(&line, address).await }))
            .unwrap()
            .unwrap_or_else(|error| format!("no {error}"))
    }

    fn until<T>(&self, what: &str, seconds: u64, found: impl Fn(&State) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(found) = found(&locked(&self.shared)) {
                return found;
            }
            if start.elapsed() > Duration::from_secs(seconds) {
                let state = locked(&self.shared);
                let machines: Vec<_> = state
                    .machines
                    .values()
                    .map(|it| format!("{} {} {:?} {:?} {:?} {:?}", it.id, it.name, it.on, it.phase(), it.wanted(), it.labels))
                    .collect();
                panic!("not within {seconds} s: {what}\n{}", machines.join("\n"));
            }
            sleep(Duration::from_millis(10));
        }
    }

    /// Asks who the program is until it is told.
    fn told(&self, machine: &str) -> String {
        for _ in 0..500 {
            match self.ask(machine, &format!("who {ID}")).as_str() {
                "" | "wait" => sleep(Duration::from_millis(10)),
                answer => return answer.into(),
            }
        }
        panic!("the program was not told who it is");
    }

    /// Forks the program, and waits until all copies run.
    fn fork(&self, program: &str, copies: usize, again: u32) {
        assert_eq!(self.ask(program, &format!("fork {ID} {copies} {again}")), "ok");
        assert_eq!(self.told(program), self.itself(program));
        self.copies_run(program, copies - 1);
    }

    fn itself(&self, machine: &str) -> String {
        format!("you 0 {} 0", locked(&self.shared).addresses[machine])
    }

    fn copies_run(&self, program: &str, number: usize) {
        self.until("all copies run", 10, |state| {
            let run = |it: &&Placed| {
                it.labels.get(OF).is_some_and(|of| of == program)
                    && it.phase() == Phase::Running
                    && state.is_alive(it.on.as_ref())
            };
            let numbers: HashSet<_> = state.machines.values().filter(run).map(|it| &it.labels[NUMBER]).collect();
            (numbers.len() == number).then_some(())
        });
    }

    /// The machine in which the program woke that was in `before`.
    fn woken(&self, before: &[&str]) -> String {
        self.until("the program wakes", 10, |state| woken(state, before))
    }

    /// Nothing is left but these machines, with a boot disk and another one each.
    fn only(&self, machines: &[&str], seconds: u64) {
        self.until("all else is gone", seconds, |state| {
            let left: HashSet<_> = state.machines.keys().map(String::as_str).collect();
            let right = left == machines.iter().copied().collect()
                && state.points.is_empty()
                && state.disks.len() == 2 * machines.len();
            right.then_some(())
        });
    }
}

fn woken(state: &State, before: &[&str]) -> Option<String> {
    let mut all = state.machines.values().filter(|it| {
        it.labels.contains_key(WOKE_IN) && it.phase() == Phase::Running && !before.contains(&it.id.as_str())
    });
    let found = all.next().map(|it| it.id.clone());
    assert!(all.next().is_none(), "the program woke twice");
    found
}

#[test]
fn a_program_goes_on_when_its_worker_is_lost() {
    let (mut world, program) = World::new(&["a", "b", "c"], "a");
    world.fork(&program, 6, 2);
    world.lose("a");
    let new = world.woken(&[]);
    {
        let state = locked(&world.shared);
        let it = &state.machines[&new];
        assert_eq!((it.on.as_deref(), it.name.as_str(), it.labels["app"].as_str()), (Some("b"), "program", "mine"));
        assert_eq!(it.shape.as_ref().unwrap().devices.len(), 3);
        assert_eq!(state.machines[&program].wanted(), Phase::Running, "not yet, as nobody has asked");
    }
    assert_eq!(world.told(&new), world.itself(&new));
    world.copies_run(&new, 5);
    assert_eq!(world.ask(&new, &format!("ended {ID}")), "ended");
    world.until("the first machine is to stop", 5, |state| {
        (state.machines[&program].wanted() == Phase::Stopped).then_some(())
    });
    assert_eq!(world.ask(&new, &format!("end {ID} well")), "ok");
    // Those on the lost worker go once it is back.
    world.until("only what is lost is left", 20, |state| {
        state.machines.values().all(|it| it.id == new || !state.is_alive(it.on.as_ref())).then_some(())
    });
    world.health("a", true);
    world.serve("a");
    world.only(&[&program, &new], 30);
    assert_eq!(locked(&world.shared).machines[&program].phase(), Phase::Stopped);
}

#[test]
fn it_goes_on_as_often_as_it_may() {
    let (mut world, program) = World::new(&["a", "b", "c", "d"], "a");
    world.fork(&program, 3, 2);
    world.lose("a");
    let second = world.woken(&[]);
    assert_eq!(world.told(&second), world.itself(&second));
    world.copies_run(&second, 2);
    world.lose("b");
    let third = world.woken(&[&second]);
    assert_eq!(world.told(&third), world.itself(&third));
    world.copies_run(&third, 2);
    world.lose("c");
    sleep(Duration::from_secs(8));
    assert_eq!(woken(&locked(&world.shared), &[&second, &third]), None);
}

#[test]
fn it_is_left_alone_unless_it_is_lost_and_may_go_on() {
    // It may not be started again, as OpenMP programs can't.
    let (mut never, program) = World::new(&["a", "b", "c"], "c");
    never.fork(&program, 3, 0);
    never.lose("c");
    // Only a copy is lost.
    let (mut copy, program) = World::new(&["a", "b", "c"], "a");
    copy.fork(&program, 3, 2);
    copy.lose("c");
    // Someone wants it to stop.
    let (mut stopped, program) = World::new(&["a", "b", "c"], "c");
    stopped.fork(&program, 3, 2);
    stopped.lose("c");
    locked(&stopped.shared).machines.get_mut(&program).unwrap().set_wanted(Phase::Stopped);
    sleep(Duration::from_secs(8));
    for world in [never, copy, stopped] {
        assert_eq!(woken(&locked(&world.shared), &[]), None);
    }
}

#[test]
fn a_program_that_was_only_out_of_reach_stays_where_it_is() {
    let (world, program) = World::new(&["a", "b", "c"], "c");
    world.fork(&program, 3, 2);
    world.health("c", false);
    let new = world.woken(&[]);
    world.health("c", true);
    assert_eq!(world.told(&new), "no this program goes on in another machine");
    assert_eq!(world.ask(&new, &format!("lost {ID}")), "ok");
    assert_eq!(world.ask(&program, &format!("who {ID}")), world.itself(&program));
    assert_eq!(world.ask(&program, &format!("ended {ID}")), "ended");
    assert_eq!(world.ask(&program, &format!("end {ID}")), "ok");
    world.only(&[&program], 20);
}

#[test]
fn a_worker_that_is_back_too_late_does_no_harm() {
    let (world, program) = World::new(&["a", "b", "c"], "c");
    world.fork(&program, 4, 2);
    world.health("c", false);
    let new = world.woken(&[]);
    assert_eq!(world.told(&new), world.itself(&new));
    world.copies_run(&new, 3);
    // Its service never stopped, and learns that the program's machine has.
    world.health("c", true);
    sleep(Duration::from_secs(2));
    world.copies_run(&new, 3);
    // The point is still there for copies that are lost.
    assert!(locked(&world.shared).points.values().any(|it| it.labels[OF] == new && !it.labels.contains_key(ENDED)));
    assert_eq!(world.ask(&new, &format!("again {ID} 1 1")), "ok");
    world.until("a lost copy is made again", 5, |state| {
        let again = |it: &Placed| it.labels.contains_key(LIFE) && it.labels[OF] == new && it.phase() == Phase::Running;
        state.machines.values().any(again).then_some(())
    });
    assert_eq!(world.ask(&new, &format!("ended {ID}")), "ended");
    assert_eq!(world.ask(&new, &format!("end {ID}")), "ok");
    world.only(&[&program, &new], 30);
}

#[test]
fn another_worker_takes_it_if_the_first_can_not() {
    let (mut world, program) = World::new(&["a", "b", "c", "d"], "d");
    world.fork(&program, 3, 1);
    locked(&world.shared).refusing.insert("a".into());
    world.lose("d");
    let new = world.woken(&[]);
    assert_eq!(locked(&world.shared).machines[&new].on.as_deref(), Some("b"));
    assert_eq!(world.told(&new), world.itself(&new));
    world.copies_run(&new, 2);
}

#[test]
fn a_service_that_crashes_right_after_the_program_was_told_goes_on() {
    let (mut world, program) = World::new(&["a", "b", "c"], "c");
    world.fork(&program, 4, 2);
    world.lose("c");
    let new = world.woken(&[]);
    world.ask(&new, &format!("who {ID}"));
    world.until("the fork is its own", 5, |state| state.points.values().any(|it| it.labels[OF] == new).then_some(()));
    world.crash("a");
    world.serve("a");
    assert_eq!(world.told(&new), world.itself(&new));
    let ended = world.ask(&new, &format!("ended {ID}"));
    for number in ended.split(' ').skip(1) {
        assert_eq!(world.ask(&new, &format!("again {ID} {number} 1")), "ok");
    }
    world.copies_run(&new, 3);
}

#[test]
fn copies_that_stayed_for_the_next_fork_go_when_the_program_is_lost() {
    const BEFORE: &str = "ffffffffffffffffffffffffffffffff";
    let (mut world, program) = World::new(&["a", "b", "c"], "a");
    assert_eq!(world.ask(&program, &format!("fork {BEFORE} 6 2")), "ok");
    world.copies_run(&program, 5);
    // The service has to know that they run, too.
    sleep(Duration::from_millis(500));
    assert_eq!(world.ask(&program, &format!("end {BEFORE} well")), "ok");
    world.until("one copy stays on each other worker", 10, |state| {
        let copies = || state.machines.values().filter(|it| it.labels.contains_key(NUMBER));
        (copies().count() == 2 && copies().all(|it| it.phase() == Phase::Paused)).then_some(())
    });
    world.fork(&program, 3, 2);
    world.lose("a");
    let new = world.woken(&[]);
    assert_eq!(world.told(&new), world.itself(&new));
    world.copies_run(&new, 2);
    assert_eq!(world.ask(&new, &format!("end {ID}")), "ok");
    // What only the lost service knew of goes while it is lost.
    world.until("the new program is alone, but for the first", 20, |state| {
        let left: HashSet<_> = state.machines.keys().collect();
        (left == HashSet::from([&program, &new]) && state.points.is_empty()).then_some(())
    });
}

#[test]
fn the_disks_of_a_lost_copy_go_when_its_worker_is_back() {
    let (world, program) = World::new(&["a", "b", "c"], "a");
    world.fork(&program, 3, 2);
    let (number, copy) = world.until("a copy is on c", 5, |state| {
        let there = state.machines.values().find(|it| it.on.as_deref() == Some("c"))?;
        Some((there.labels[NUMBER].clone(), there.id.clone()))
    });
    world.health("c", false);
    assert_eq!(world.ask(&program, &format!("again {ID} {number} 1")), "ok");
    world.until("the lost copy's machine is gone", 20, |state| (!state.machines.contains_key(&copy)).then_some(()));
    world.copies_run(&program, 2);
    assert_eq!(world.ask(&program, &format!("end {ID}")), "ok");
    sleep(Duration::from_secs(2));
    assert!(!locked(&world.shared).held.is_empty());
    world.health("c", true);
    world.only(&[&program], 30);
}
