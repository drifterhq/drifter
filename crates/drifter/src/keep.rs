use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const BEAT: Duration = Duration::from_millis(500);
const EVERY: Duration = Duration::from_secs(10);
const PATIENCE: Duration = Duration::from_secs(2);
const MISSES: u32 = 2;
const STARTS: usize = 5;
const WINDOW: Duration = Duration::from_secs(600);
const PEER: &str = "org.freedesktop.DBus.Peer";
const GONE: [&str; 6] = [
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
    "org.freedesktop.DBus.Error.NoReply",
    "org.freedesktop.DBus.Error.Timeout",
    "org.freedesktop.DBus.Error.TimedOut",
    "org.freedesktop.DBus.Error.Disconnected",
];

type Body = Arc<dyn Fn(&Life, &Service) + Send + Sync>;

pub struct Service {
    pub thread: &'static str,
    pub name: &'static str,
    pub path: &'static str,
    pub address: Option<String>,
    pub every: Duration,
}

impl Service {
    pub fn new(thread: &'static str, name: &'static str, path: &'static str) -> Service {
        Service {
            thread,
            name,
            path,
            address: None,
            every: EVERY,
        }
    }

    pub fn address(&self) -> Result<String, String> {
        match &self.address {
            Some(address) => Ok(address.clone()),
            None => crate::tray::bus_address(),
        }
    }
}

#[derive(Clone)]
pub struct Life {
    born: u64,
    now: Arc<AtomicU64>,
}

impl Life {
    pub fn over(&self) -> bool {
        self.now.load(Ordering::SeqCst) != self.born
    }

    pub fn rest(&self) {
        while !self.over() {
            std::thread::park_timeout(BEAT);
        }
    }
}

pub fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn own(connection: &zbus::blocking::Connection, name: &str) -> Result<(), String> {
    use zbus::fdo::{RequestNameFlags as Flag, RequestNameReply as Reply};
    let flags = Flag::AllowReplacement | Flag::ReplaceExisting | Flag::DoNotQueue;
    match connection.request_name_with_flags(name, flags) {
        Ok(Reply::PrimaryOwner | Reply::AlreadyOwner) => Ok(()),
        Ok(_) => Err(format!("{name} belongs to another program")),
        Err(error) => Err(error.to_string()),
    }
}

pub fn keep(
    service: Service,
    body: impl Fn(&Life, &Service) + Send + Sync + 'static,
) -> Result<(), String> {
    let thread = service.thread;
    let body: Body = Arc::new(body);
    std::thread::Builder::new()
        .name(format!("{thread}-keep"))
        .spawn(move || watch(Arc::new(service), body))
        .map(|_| ())
        .map_err(|error| format!("cannot start {thread}: {error}"))
}

fn watch(service: Arc<Service>, body: Body) {
    let now = Arc::new(AtomicU64::new(0));
    let mut starts: Vec<Instant> = Vec::new();
    let mut probe = None;
    loop {
        let born = now.fetch_add(1, Ordering::SeqCst) + 1;
        let life = Life {
            born,
            now: now.clone(),
        };
        let (done, ended) = channel::<bool>();
        let run = body.clone();
        let told = service.clone();
        let spawned = std::thread::Builder::new()
            .name(service.thread.to_string())
            .spawn(move || {
                let work = std::panic::AssertUnwindSafe(|| run(&life, &told));
                let crashed = std::panic::catch_unwind(work).is_err();
                let _ = done.send(crashed);
            });
        if let Err(error) = spawned {
            log!("drifter: cannot start {}: {error}", service.thread);
            return;
        }
        starts.push(Instant::now());

        let mut missed = 0;
        let why = loop {
            match ended.recv_timeout(service.every) {
                Ok(false) => return,
                Ok(true) | Err(RecvTimeoutError::Disconnected) => break "crashed",
                Err(RecvTimeoutError::Timeout) => {}
            }
            match answers(&mut probe, &service) {
                Some(false) => missed += 1,
                _ => missed = 0,
            }
            if missed >= MISSES {
                break "stopped answering";
            }
        };

        starts.retain(|at| at.elapsed() < WINDOW);
        if starts.len() >= STARTS {
            now.fetch_add(1, Ordering::SeqCst);
            log!(
                "drifter: {} {why} {} times in ten minutes, it stays off",
                service.name,
                starts.len()
            );
            return;
        }
        log!("drifter: {} {why}, starting it again", service.name);
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn answers(probe: &mut Option<zbus::blocking::Connection>, service: &Service) -> Option<bool> {
    for _ in 0..2 {
        if probe.is_none() {
            let address = service.address().ok()?;
            *probe = zbus::blocking::connection::Builder::address(address.as_str())
                .and_then(|builder| builder.method_timeout(PATIENCE).build())
                .ok();
        }
        let bus = probe.as_ref()?;
        match bus.call_method(Some(service.name), service.path, Some(PEER), "Ping", &()) {
            Ok(_) => return Some(true),
            Err(zbus::Error::MethodError(name, _, _)) if !GONE.contains(&name.as_str()) => {
                return Some(true);
            }
            Err(_) => *probe = None,
        }
    }
    Some(false)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub struct Bus {
        daemon: std::process::Child,
        pub address: String,
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    pub fn bus() -> Bus {
        use std::io::BufRead;
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon runs");
        let mut address = String::new();
        std::io::BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Bus {
            daemon,
            address: address.trim().to_string(),
        }
    }

    pub fn until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    struct Echo;

    #[zbus::interface(name = "org.drifter.Echo1")]
    impl Echo {
        fn hello(&self) -> String {
            "hello".to_string()
        }
    }

    const NAME: &str = "org.drifter.Echo";
    const PATH: &str = "/org/drifter/Echo";

    fn serve(service: &Service) -> zbus::blocking::Connection {
        let address = service.address().unwrap();
        let connection = zbus::blocking::connection::Builder::address(address.as_str())
            .and_then(|builder| builder.serve_at(PATH, Echo))
            .and_then(|builder| builder.build())
            .expect("the echo service connects");
        own(&connection, service.name).expect("the echo service takes its name");
        connection
    }

    fn fast(bus: &Bus) -> Service {
        Service {
            address: Some(bus.address.clone()),
            every: Duration::from_millis(300),
            ..Service::new("drifter-echo", NAME, PATH)
        }
    }

    fn hello(bus: &Bus) -> bool {
        zbus::blocking::connection::Builder::address(bus.address.as_str())
            .and_then(|builder| builder.method_timeout(Duration::from_secs(1)).build())
            .and_then(|client| client.call_method(Some(NAME), PATH, Some("org.drifter.Echo1"), "Hello", &()))
            .is_ok()
    }

    #[test]
    fn a_service_that_crashes_is_started_again() {
        let bus = bus();
        let lives = Arc::new(AtomicU64::new(0));
        let count = lives.clone();
        keep(fast(&bus), move |life, service| {
            let _connection = serve(service);
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(200));
                panic!("the first life ends in a crash");
            }
            life.rest();
        })
        .unwrap();
        assert!(until(Duration::from_secs(10), || lives.load(Ordering::SeqCst) == 2), "a second life starts");
        assert!(until(Duration::from_secs(5), || hello(&bus)), "the second life answers");
    }

    #[test]
    fn a_service_that_stops_answering_is_replaced() {
        let bus = bus();
        let lives = Arc::new(AtomicU64::new(0));
        let count = lives.clone();
        keep(fast(&bus), move |life, service| {
            let connection = serve(service);
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                let rule = zbus::MatchRule::try_from("type='signal',interface='org.drifter.Flood1'").unwrap();
                let _never_read = zbus::blocking::MessageIterator::for_match_rule(rule, &connection, Some(1)).unwrap();
                let flood = zbus::blocking::connection::Builder::address(service.address().unwrap().as_str())
                    .and_then(|builder| builder.build())
                    .unwrap();
                for _ in 0..8 {
                    flood.emit_signal(None::<&str>, "/", "org.drifter.Flood1", "Drop", &()).unwrap();
                }
                loop {
                    std::thread::park();
                }
            }
            life.rest();
        })
        .unwrap();
        assert!(until(Duration::from_secs(20), || lives.load(Ordering::SeqCst) == 2), "a second life starts");
        assert!(until(Duration::from_secs(5), || hello(&bus)), "the second life answers");
    }
}
