use std::collections::{HashMap, HashSet};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use drifter_core::spatial::{self, Graph, Stream, Way};

const EVERY: Duration = Duration::from_millis(100);
const RECHECK: Duration = Duration::from_secs(1);
const IDLE: Duration = Duration::from_secs(3600);
const ANCESTORS: usize = 8;
const RETRY: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_secs(2);
const EVEN: (f64, f64) = (1.0, 1.0);

#[derive(Debug, Clone, PartialEq)]
pub struct Seat {
    pub pid: u32,
    pub app: String,
    pub pan: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub on: bool,
    pub mix: f64,
    pub ignore: Vec<String>,
    pub seats: Vec<Seat>,
}

impl Scene {
    pub fn off() -> Scene {
        Scene {
            on: false,
            mix: 0.0,
            ignore: Vec::new(),
            seats: Vec::new(),
        }
    }
}

pub struct Spatial {
    tx: Sender<Scene>,
    last: Option<Scene>,
}

impl Spatial {
    pub fn start() -> Option<Spatial> {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("drifter-spatial".into())
            .spawn(move || run(rx))
            .ok()?;
        Some(Spatial { tx, last: None })
    }

    pub fn tell(&mut self, scene: Scene) {
        if self.last.as_ref() == Some(&scene) {
            return;
        }
        if self.tx.send(scene.clone()).is_ok() {
            self.last = Some(scene);
        }
    }
}

#[derive(Default)]
struct Engine {
    graph: Graph,
    read: Option<Instant>,
    stale: bool,
    ours: HashSet<u32>,
    stages: HashMap<u32, Child>,
    tried: HashMap<u32, Instant>,
}

fn run(rx: Receiver<Scene>) {
    let mut scene: Option<Scene> = None;
    let mut engine = Engine::default();
    let mut applied: Option<Instant> = None;
    loop {
        let wait = match &scene {
            Some(_) if engine.stale => EVERY,
            Some(held) if held.on || engine.holds() => RECHECK,
            _ => IDLE,
        };
        match rx.recv_timeout(wait) {
            Ok(fresh) => scene = Some(fresh),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                engine.apply(&Scene::off());
                return;
            }
        }
        if let Some(at) = applied {
            let gone = at.elapsed();
            if gone < EVERY {
                std::thread::sleep(EVERY - gone);
            }
        }
        while let Ok(fresh) = rx.try_recv() {
            scene = Some(fresh);
        }
        if let Some(held) = &scene {
            engine.apply(held);
            applied = Some(Instant::now());
        }
    }
}

impl Engine {
    fn holds(&self) -> bool {
        !self.ours.is_empty() || !self.stages.is_empty()
    }

    fn apply(&mut self, scene: &Scene) {
        if !scene.on && !self.holds() {
            return;
        }
        if self.stale || self.read.is_none_or(|at| at.elapsed() >= RECHECK) {
            let Some(text) = tool("pw-dump", &[]) else {
                return;
            };
            self.graph = spatial::read_graph(&text);
            self.read = Some(Instant::now());
            self.stale = false;
        }
        self.stages.retain(|_, child| !matches!(child.try_wait(), Ok(Some(_)) | Err(_)));
        let mut graph = std::mem::take(&mut self.graph);
        self.ours.retain(|id| graph.streams.iter().any(|stream| stream.id == *id));
        self.tried.retain(|id, _| graph.streams.iter().any(|stream| stream.id == *id));
        let mut staged = HashSet::new();
        for stream in &mut graph.streams {
            let wanted = match scene.on {
                true => aim(scene, stream),
                false => None,
            };
            let held = scene.on && self.stages.contains_key(&stream.id);
            match stream.way() {
                Way::Direct => self.direct(stream, wanted),
                Way::Bus if wanted.is_some() || held => {
                    staged.insert(stream.id);
                    self.stage(stream, graph.buses.get_mut(&stream.id), wanted.unwrap_or(EVEN));
                }
                _ => {}
            }
        }
        self.release(&mut graph, &staged);
        self.graph = graph;
    }

    fn direct(&mut self, stream: &mut Stream, wanted: Option<(f64, f64)>) {
        let target = match wanted {
            Some(gains) => gains,
            None if self.ours.contains(&stream.id) => EVEN,
            None => return,
        };
        if spatial::moved(stream.balance(), target) {
            let volumes = stream.panned(target);
            if !set_volumes(stream.id, volumes) {
                self.stale = true;
                return;
            }
            stream.volumes = volumes.to_vec();
        }
        match spatial::moved(EVEN, target) {
            true => self.ours.insert(stream.id),
            false => self.ours.remove(&stream.id),
        };
    }

    fn stage(&mut self, stream: &mut Stream, bus: Option<&mut spatial::Bus>, gains: (f64, f64)) {
        let name = spatial::bus_name(stream.id);
        let fresh = |tried: &HashMap<u32, Instant>| tried.get(&stream.id).is_some_and(|at| at.elapsed() < SETTLE);
        let Some(bus) = bus else {
            let rested = self.tried.get(&stream.id).is_none_or(|at| at.elapsed() >= RETRY);
            if !self.stages.contains_key(&stream.id) && rested {
                self.tried.insert(stream.id, Instant::now());
                if let Some(child) = open_stage(stream.id) {
                    self.stages.insert(stream.id, child);
                }
            }
            self.stale |= fresh(&self.tried);
            return;
        };
        let (Some(_), Some((out, volumes))) = (bus.sink, bus.out.as_mut()) else {
            self.stale |= fresh(&self.tried);
            return;
        };
        if spatial::moved(spatial::balance_of(volumes), gains) {
            let wanted = [spatial::linear(gains.0), spatial::linear(gains.1)];
            if !set_volumes(*out, wanted) {
                self.stale = true;
                return;
            }
            *volumes = wanted.to_vec();
        }
        if stream.target.as_deref() != Some(name.as_str()) {
            match tool("pw-metadata", &[&stream.id.to_string(), "target.object", &name]) {
                Some(_) => stream.target = Some(name),
                None => self.stale = true,
            }
        }
    }

    fn release(&mut self, graph: &mut Graph, staged: &HashSet<u32>) {
        let mut done: Vec<u32> = self.stages.keys().chain(graph.buses.keys()).copied().collect();
        done.retain(|id| !staged.contains(id));
        done.sort_unstable();
        done.dedup();
        for id in done {
            let name = spatial::bus_name(id);
            if let Some(stream) = graph.streams.iter_mut().find(|stream| stream.id == id)
                && stream.target.as_deref() == Some(name.as_str())
            {
                tool("pw-metadata", &["-d", &id.to_string(), "target.object"]);
                stream.target = None;
            }
            match self.stages.remove(&id) {
                Some(mut child) => {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                None => {
                    let bus = graph.buses.get(&id);
                    let nodes = [bus.and_then(|bus| bus.sink), bus.and_then(|bus| bus.out.as_ref().map(|(out, _)| *out))];
                    for node in nodes.into_iter().flatten() {
                        tool("pw-cli", &["destroy", &node.to_string()]);
                    }
                }
            }
            graph.buses.remove(&id);
            self.stale = true;
        }
    }
}

fn aim(scene: &Scene, stream: &Stream) -> Option<(f64, f64)> {
    let seat = seat_for(scene, stream)?;
    match spatial::ignored(&scene.ignore, &seat.app, &stream.binary, &stream.name) {
        true => None,
        false => Some(spatial::gains(seat.pan, scene.mix)),
    }
}

fn seat_for<'a>(scene: &'a Scene, stream: &Stream) -> Option<&'a Seat> {
    let seats = || scene.seats.iter().rev();
    stream
        .pids
        .iter()
        .find_map(|pid| seats().find(|seat| seat.pid == *pid))
        .or_else(|| seats().find(|seat| spatial::same_app(&seat.app, &stream.binary, &stream.name)))
        .or_else(|| stream.pids.iter().find_map(|pid| seat_of(scene, *pid)))
}

fn seat_of(scene: &Scene, pid: u32) -> Option<&Seat> {
    let mut at = pid;
    for _ in 0..ANCESTORS {
        if let Some(seat) = scene.seats.iter().rev().find(|seat| seat.pid == at) {
            return Some(seat);
        }
        let stat = std::fs::read_to_string(format!("/proc/{at}/stat")).ok()?;
        at = spatial::parent(&stat).filter(|up| *up > 1)?;
    }
    None
}

fn set_volumes(node: u32, volumes: [f64; 2]) -> bool {
    let props = format!("{{ channelVolumes: [ {:.5}, {:.5} ] }}", volumes[0], volumes[1]);
    tool("pw-cli", &["set-param", &node.to_string(), "Props", &props]).is_some()
}

fn open_stage(stream: u32) -> Option<Child> {
    let (sink, out, label) = (spatial::bus_name(stream), spatial::bus_out(stream), spatial::BUS_LABEL);
    let capture = format!(
        "{{ media.class = Audio/Sink node.name = {sink} node.description = \"{label}\" node.virtual = true state.restore-props = false }}"
    );
    let playback = format!(
        "{{ node.name = {out} node.description = \"{label}\" media.name = \"{label}\" state.restore-props = false state.restore-target = false }}"
    );
    let mut command = Command::new("pw-loopback");
    command
        .args(["--name", &sink, "--channels", "2", "--channel-map", "[ FL FR ]"])
        .args(["--capture-props", &capture, "--playback-props", &playback])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    command.spawn().ok()
}

fn tool(program: &str, args: &[&str]) -> Option<String> {
    Command::new(program)
        .env("LC_ALL", "C")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
}
