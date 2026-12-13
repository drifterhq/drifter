use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};

use drifter_core::image::Image;
use smithay::reexports::calloop::channel::{Channel, SyncSender, sync_channel};

use crate::keep::{Life, Service, held};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(1);
const QUEUE: usize = 256;

#[derive(Clone)]
pub struct Icon {
    pub service: String,
    pub title: String,
    pub image: Image,
    pub symbolic: bool,
    pub placeholder: bool,
    pub network: bool,
}

const NETWORK: [&str; 6] = ["nm-applet", "nm-tray", "network-manager-applet", "iwgtk", "connman-gtk", "cmst"];

fn network(id: Option<&str>, comm: Option<&str>) -> bool {
    [id, comm]
        .into_iter()
        .flatten()
        .any(|name| NETWORK.iter().any(|known| name.eq_ignore_ascii_case(known)))
}

pub enum Update {
    Icons(Vec<Icon>),
    Menu {
        service: String,
        trail: Vec<i32>,
        items: Vec<drifter_core::menu::Item>,
        at: (f64, f64),
    },
}

pub enum Click {
    Left,
    Middle,
}

enum Job {
    Look,
    Poke(String, Click, i32, i32, [u8; 3]),
    Menu(String, Vec<i32>, f64, f64, [u8; 3]),
    Choose(String, i32),
}

pub struct Tray {
    jobs: Sender<Job>,
}

impl Tray {
    pub fn click(&self, service: &str, click: Click, x: i32, y: i32, ink: [u8; 3]) {
        let _ = self.jobs.send(Job::Poke(service.to_string(), click, x, y, ink));
    }

    pub fn ask_menu(&self, service: &str, trail: Vec<i32>, x: f64, y: f64, ink: [u8; 3]) {
        let _ = self.jobs.send(Job::Menu(service.to_string(), trail, x, y, ink));
    }

    pub fn choose(&self, service: &str, id: i32) {
        let _ = self.jobs.send(Job::Choose(service.to_string(), id));
    }
}

pub fn start() -> Result<(Tray, Channel<Update>), String> {
    start_on(Service::new("drifter-tray", WATCHER, WATCHER_PATH))
}

fn start_on(service: Service) -> Result<(Tray, Channel<Update>), String> {
    let (icon_tx, icon_rx) = sync_channel::<Update>(8);
    let (job_tx, job_rx) = channel();
    let items: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let asking = Mutex::new(job_tx.clone());
    let sender = Mutex::new(icon_tx);
    let jobs = Mutex::new(job_rx);
    crate::keep::keep(service, move |life, service| {
        let wake = held(&sender).clone();
        let look = held(&asking).clone();
        serve(life, service, items.clone(), wake, look, &jobs)
    })?;

    Ok((Tray { jobs: job_tx }, icon_rx))
}

pub fn bus_address() -> Result<String, String> {
    if let Some(set) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS")
        && !set.is_empty()
    {
        return set
            .into_string()
            .map_err(|_| "DBUS_SESSION_BUS_ADDRESS is not readable text".to_string());
    }

    let uid = smithay::reexports::rustix::process::getuid().as_raw();
    let path = format!("/run/user/{uid}/bus");
    if std::path::Path::new(&path).exists() {
        return Ok(format!("unix:path={path}"));
    }
    Err(format!("no session bus. {path} does not exist"))
}

struct Watcher {
    items: Arc<Mutex<Vec<String>>>,
    look: Sender<Job>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(
        &mut self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) {
        let sender = header.sender().map(|name| name.to_string());
        let full = match (service.starts_with('/'), sender) {
            (true, Some(owner)) => format!("{owner}{service}"),
            _ => service.to_string(),
        };

        let mut items = held(&self.items);
        if !items.contains(&full) {
            items.push(full);
        }
        drop(items);
        self.refresh();
    }

    fn register_status_notifier_host(&mut self, _service: &str) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        held(&self.items).clone()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

impl Watcher {
    fn refresh(&self) {
        let _ = self.look.send(Job::Look);
    }
}

fn split(service: &str) -> (String, String) {
    match service.find('/') {
        Some(cut) => (service[..cut].to_string(), service[cut..].to_string()),
        None => (service.to_string(), "/StatusNotifierItem".to_string()),
    }
}

fn owned_by(service: &str, name: &str) -> bool {
    split(service).0 == name
}

fn reach<P>(
    connection: &zbus::blocking::Connection,
    name: String,
    path: P,
    face: &'static str,
) -> Option<zbus::blocking::Proxy<'static>>
where
    P: TryInto<zbus::zvariant::ObjectPath<'static>>,
    P::Error: Into<zbus::Error>,
{
    zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'static>>::new(connection)
        .destination(name)
        .ok()?
        .path(path)
        .ok()?
        .interface(face)
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .ok()
}

fn read_icon(connection: &zbus::blocking::Connection, service: &str) -> Option<Icon> {
    let (name, path) = split(service);
    let proxy = reach(connection, name.clone(), path, ITEM)?;

    let found = pixmap(&proxy).map(|image| (image, false)).or_else(|| named(&proxy));
    let placeholder = found.is_none();
    let (image, symbolic) = found.unwrap_or_else(|| (placeholder_image(), false));
    let text = |key: &str| proxy.get_property::<String>(key).ok().filter(|text| !text.is_empty());
    let id = text("Id");
    let comm = owner_command(connection, &name);
    let network = network(id.as_deref(), comm.as_deref());
    let desktop = |key: &str| crate::apps::find(key).and_then(|entry| entry.name);
    let title = label(Label {
        tip: tip(&proxy),
        title: text("Title"),
        id_name: id.as_deref().and_then(desktop),
        comm_name: comm.as_deref().and_then(desktop),
        id,
        comm,
        service: service.to_string(),
    });

    Some(Icon {
        service: service.to_string(),
        title,
        image,
        symbolic,
        placeholder,
        network,
    })
}

struct Label {
    tip: Option<String>,
    title: Option<String>,
    id_name: Option<String>,
    comm_name: Option<String>,
    id: Option<String>,
    comm: Option<String>,
    service: String,
}

fn label(found: Label) -> String {
    let pretty = |id: &str| {
        let words: Vec<String> = id
            .split(['-', '_', '.'])
            .filter(|word| !word.is_empty())
            .map(|word| {
                let mut chars = word.chars();
                chars.next().map_or(String::new(), |first| first.to_uppercase().chain(chars).collect())
            })
            .collect();
        words.join(" ")
    };
    found
        .tip
        .or(found.title)
        .or(found.id_name)
        .or(found.comm_name)
        .or_else(|| found.id.as_deref().map(pretty).filter(|text| !text.is_empty()))
        .or(found.comm)
        .unwrap_or(found.service)
}

fn owner_command(connection: &zbus::blocking::Connection, name: &str) -> Option<String> {
    let bus = zbus::blocking::fdo::DBusProxy::new(connection).ok()?;
    let owner = zbus::names::BusName::try_from(name).ok()?;
    let pid = bus.get_connection_unix_process_id(owner).ok()?;
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(comm.trim().to_string()).filter(|comm| !comm.is_empty())
}

fn placeholder_image() -> Image {
    let mut canvas = drifter_core::paint::Canvas::new(24, 24);
    canvas.circle(drifter_core::Vec2::new(12.0, 12.0), 9.0, [255, 255, 255], 0.55);
    canvas.circle(drifter_core::Vec2::new(12.0, 12.0), 4.0, [255, 255, 255], 1.0);
    canvas.image
}

fn tip(proxy: &zbus::blocking::Proxy<'_>) -> Option<String> {
    let (_, _, title, body) = proxy
        .get_property::<(String, Vec<(i32, i32, Vec<u8>)>, String, String)>("ToolTip")
        .ok()?;
    [title, body].into_iter().find(|text| !text.is_empty())
}

type Node = (
    i32,
    HashMap<String, zbus::zvariant::OwnedValue>,
    Vec<zbus::zvariant::OwnedValue>,
);

fn read_menu(
    connection: &zbus::blocking::Connection,
    service: &str,
    parent: i32,
    ink: [u8; 3],
) -> Option<Vec<drifter_core::menu::Item>> {
    use zbus::zvariant::{OwnedObjectPath, Value};

    let (name, path) = split(service);
    let item = reach(connection, name.clone(), path, ITEM)?;
    let menu_path: OwnedObjectPath = item.get_property("Menu").ok()?;

    let menu = reach(connection, name, menu_path, MENU)?;
    let _ = menu.call_method("AboutToShow", &(parent,));
    if parent != 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|gap| gap.as_secs() as u32)
            .unwrap_or(0);
        let data = Value::I32(0);
        let _ = menu.call_method("Event", &(parent, "opened", &data, now));
    }

    let layout: (u32, Node) = menu
        .call("GetLayout", &(parent, 1i32, Vec::<String>::new()))
        .ok()?;

    let mut items = Vec::new();
    for child in layout.1.2 {
        let value = Value::from(child);
        let Value::Structure(node) = value else {
            continue;
        };
        let fields = node.into_fields();
        if fields.len() < 2 {
            continue;
        }
        let id = match &fields[0] {
            Value::I32(id) => *id,
            _ => continue,
        };
        let Value::Dict(props) = &fields[1] else {
            continue;
        };

        let text = |key: &str| -> Option<String> {
            props
                .get::<&str, Value>(&key)
                .ok()
                .flatten()
                .and_then(|value| match value {
                    Value::Str(text) => Some(text.to_string()),
                    _ => None,
                })
        };
        let flag = |key: &str| -> Option<bool> {
            props
                .get::<&str, Value>(&key)
                .ok()
                .flatten()
                .and_then(|value| match value {
                    Value::Bool(on) => Some(on),
                    _ => None,
                })
        };

        if flag("visible") == Some(false) {
            continue;
        }
        if text("type").as_deref() == Some("separator") {
            items.push(drifter_core::menu::Item::rule(id));
            continue;
        }

        let label = text("label").unwrap_or_default();
        if label.is_empty() {
            continue;
        }
        let mut entry = drifter_core::menu::Item::line(id, &label);
        entry.enabled = flag("enabled").unwrap_or(true);
        if text("children-display").as_deref() == Some("submenu") {
            entry.children = true;
            entry.trail = drifter_core::rows::Trail::Chevron;
        }
        let toggled = props
            .get::<&str, Value>(&"toggle-state")
            .ok()
            .flatten()
            .and_then(|value| match value {
                Value::I32(state) => Some(state == 1),
                _ => None,
            })
            .unwrap_or(false);
        match text("toggle-type").as_deref() {
            Some("checkmark") => entry.trail = drifter_core::rows::Trail::Check(toggled),
            Some("radio") => entry.trail = drifter_core::rows::Trail::Radio(toggled),
            _ => {}
        }
        if !entry.children
            && matches!(entry.trail, drifter_core::rows::Trail::None)
            && let Some(keys) = props.get::<&str, Value>(&"shortcut").ok().flatten().and_then(|value| shortcut_words(&value))
        {
            entry.trail = drifter_core::rows::Trail::Shortcut(keys);
        }
        let icon = props
            .get::<&str, Value>(&"icon-data")
            .ok()
            .flatten()
            .and_then(|value| Vec::<u8>::try_from(value).ok())
            .and_then(|bytes| drifter_core::image::decode_png(&bytes).ok())
            .or_else(|| {
                let name = text("icon-name")?;
                let path = drifter_core::icon::find(&name, None, 32)?;
                let mut image = drifter_core::image::load_sized(&path, 32).ok()?;
                if drifter_core::icon::is_symbolic(&path) {
                    image.tint(ink);
                }
                Some(image)
            });
        items.push(entry.icon(icon.map(Arc::new)));
    }

    Some(items)
}

fn shortcut_words(value: &zbus::zvariant::Value<'_>) -> Option<String> {
    let combos = Vec::<Vec<String>>::try_from(value.try_clone().ok()?).ok()?;
    let combo = combos.into_iter().next()?;
    let words: Vec<String> = combo
        .iter()
        .map(|part| match part.as_str() {
            "Control" => "Ctrl".to_string(),
            "Super" => "Super".to_string(),
            "Alt" => "Alt".to_string(),
            "Shift" => "Shift".to_string(),
            key if key.chars().count() == 1 => key.to_uppercase(),
            key => key.to_string(),
        })
        .collect();
    (!words.is_empty()).then(|| words.join("+"))
}

fn pixmap(proxy: &zbus::blocking::Proxy<'_>) -> Option<Image> {
    let pixmaps: Vec<(i32, i32, Vec<u8>)> = proxy.get_property("IconPixmap").ok()?;
    let (width, height, argb) = pixmaps
        .into_iter()
        .filter(|(w, h, bytes)| {
            *w > 0 && *h > 0 && bytes.len() >= (*w as usize) * (*h as usize) * 4
        })
        .min_by_key(|(w, _, _)| (*w - 24).abs())?;

    let mut rgba = Vec::with_capacity(argb.len());
    for pixel in argb.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[pixel[1], pixel[2], pixel[3], pixel[0]]);
    }

    let mut image = Image {
        width: width as u32,
        height: height as u32,
        rgba,
    };
    image.premultiply();
    Some(image)
}

fn named(proxy: &zbus::blocking::Proxy<'_>) -> Option<(Image, bool)> {
    let name: String = proxy.get_property("IconName").ok()?;
    if name.is_empty() {
        return None;
    }
    let theme: String = proxy.get_property("IconThemePath").unwrap_or_default();
    let own = (!theme.is_empty()).then(|| std::path::PathBuf::from(theme));
    let path = match name.ends_with("-symbolic") {
        true => None,
        false => drifter_core::icon::find(&format!("{name}-symbolic"), own.as_deref(), 24),
    }
    .or_else(|| drifter_core::icon::find(&name, own.as_deref(), 24))?;
    let image = drifter_core::image::load_sized(&path, 24).ok()?;
    let image = match (image.width, image.height) {
        (24, 24) => image,
        _ => image.scaled(24, 24),
    };
    Some((image, drifter_core::icon::is_symbolic(&path)))
}

fn read_icons(connection: &zbus::blocking::Connection, names: &[String]) -> Vec<Icon> {
    std::thread::scope(|scope| {
        let reading: Vec<_> = names
            .iter()
            .map(|service| scope.spawn(move || read_icon(connection, service)))
            .collect();
        reading
            .into_iter()
            .filter_map(|job| job.join().ok().flatten())
            .collect()
    })
}

fn choose(connection: &zbus::blocking::Connection, service: &str, id: i32) {
    let (name, path) = split(service);
    let Some(item) = reach(connection, name.clone(), path, ITEM) else {
        return;
    };
    let Ok(menu_path) = item.get_property::<zbus::zvariant::OwnedObjectPath>("Menu") else {
        return;
    };
    let Some(menu) = reach(connection, name, menu_path, MENU) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|gap| gap.as_secs() as u32)
        .unwrap_or(0);
    let data = zbus::zvariant::Value::I32(0);
    if let Err(error) = menu.call_method("Event", &(id, "clicked", &data, now)) {
        log!("drifter: tray menu click failed: {error}");
    }
}

fn poke(
    connection: &zbus::blocking::Connection,
    service: &str,
    click: Click,
    x: i32,
    y: i32,
) -> bool {
    let (name, path) = split(service);
    let Some(proxy) = reach(connection, name, path, ITEM) else {
        return false;
    };
    let method = match click {
        Click::Left => {
            if proxy.get_property::<bool>("ItemIsMenu").unwrap_or(false) {
                return false;
            }
            "Activate"
        }
        Click::Middle => "SecondaryActivate",
    };
    match proxy.call_method(method, &(x, y)) {
        Ok(_) => true,
        Err(error) => {
            log!("drifter: tray {method} failed: {error}");
            false
        }
    }
}

fn send_menu(
    connection: &zbus::blocking::Connection,
    wake: &SyncSender<Update>,
    service: String,
    trail: Vec<i32>,
    at: (f64, f64),
    ink: [u8; 3],
) {
    let parent = trail.last().copied().unwrap_or(0);
    match read_menu(connection, &service, parent, ink) {
        Some(items) if !items.is_empty() || parent != 0 => {
            let _ = wake.send(Update::Menu {
                service,
                trail,
                items,
                at,
            });
        }
        _ => log!("drifter: {service} offers no menu"),
    }
}

fn serve(
    life: &Life,
    service: &Service,
    items: Arc<Mutex<Vec<String>>>,
    wake: SyncSender<Update>,
    look: Sender<Job>,
    jobs: &Mutex<Receiver<Job>>,
) {
    let address = match service.address() {
        Ok(address) => address,
        Err(error) => {
            log!("drifter: no tray: {error}");
            return;
        }
    };

    let watcher = Watcher {
        items: items.clone(),
        look: look.clone(),
    };
    let built = zbus::blocking::connection::Builder::address(address.as_str())
        .map(|builder| builder.method_timeout(PATIENCE))
        .and_then(|builder| builder.serve_at(WATCHER_PATH, watcher))
        .and_then(|builder| builder.build());
    let connection = match built {
        Ok(connection) => connection,
        Err(error) => {
            log!("drifter: no tray: {address}: {error}");
            return;
        }
    };
    if let Err(error) = crate::keep::own(&connection, WATCHER) {
        log!("drifter: no tray: {error}");
        log!("drifter: {address} may already have a tray owning {WATCHER}");
        return;
    }

    out!("tray        {address}");
    out!("            owns {WATCHER}");

    listen(&connection, life, &items, &look);
    if !held(&items).is_empty() {
        let _ = look.send(Job::Look);
    }

    let mut waiting: VecDeque<Job> = VecDeque::new();
    let mut shown = None;
    while !life.over() {
        let job = match waiting.pop_front() {
            Some(job) => job,
            None => match held(jobs).recv_timeout(crate::keep::BEAT) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    log!("drifter: the tray stopped listening");
                    break;
                }
            },
        };

        match job {
            Job::Look => {
                let behind: Vec<Job> = held(jobs).try_iter().collect();
                waiting.extend(behind.into_iter().filter(|job| !matches!(job, Job::Look)));
                let names = held(&items).clone();
                let icons = read_icons(&connection, &names);
                if shown != Some(icons.len()) {
                    shown = Some(icons.len());
                    out!("drifter: tray has {} icon(s)", icons.len());
                }
                let _ = wake.send(Update::Icons(icons));
            }
            Job::Menu(service, trail, x, y, ink) => {
                let connection = connection.clone();
                let wake = wake.clone();
                std::thread::spawn(move || send_menu(&connection, &wake, service, trail, (x, y), ink));
            }
            Job::Choose(service, id) => {
                let connection = connection.clone();
                std::thread::spawn(move || choose(&connection, &service, id));
            }
            Job::Poke(service, click, x, y, ink) => {
                let connection = connection.clone();
                let wake = wake.clone();
                std::thread::spawn(move || {
                    let left = matches!(click, Click::Left);
                    if !poke(&connection, &service, click, x, y) && left {
                        let at = (f64::from(x), f64::from(y));
                        send_menu(&connection, &wake, service, Vec::new(), at, ink);
                    }
                });
            }
        }
    }
    let _ = connection.close();
}

fn listen(
    connection: &zbus::blocking::Connection,
    life: &Life,
    items: &Arc<Mutex<Vec<String>>>,
    look: &Sender<Job>,
) {
    let rules = [
        format!("type='signal',interface='{ITEM}'"),
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'"
            .to_string(),
    ];
    for rule in rules {
        let heard = zbus::MatchRule::try_from(rule.as_str())
            .and_then(|rule| zbus::blocking::MessageIterator::for_match_rule(rule, connection, Some(QUEUE)));
        let messages = match heard {
            Ok(messages) => messages,
            Err(error) => {
                log!("drifter: the tray cannot hear {rule}: {error}");
                continue;
            }
        };
        let (life, items, look) = (life.clone(), items.clone(), look.clone());
        let spawned = std::thread::Builder::new()
            .name("drifter-tray-signals".to_string())
            .spawn(move || {
                for message in messages {
                    let Ok(message) = message else {
                        break;
                    };
                    if life.over() {
                        break;
                    }
                    if changed(&message, &items) && look.send(Job::Look).is_err() {
                        break;
                    }
                }
            });
        if let Err(error) = spawned {
            log!("drifter: the tray cannot hear {rule}: {error}");
        }
    }
}

fn changed(message: &zbus::Message, items: &Mutex<Vec<String>>) -> bool {
    let header = message.header();
    let face = header.interface().map(|face| face.as_str().to_string());
    match face.as_deref() {
        Some(ITEM) => true,
        Some("org.freedesktop.DBus") => {
            let Ok((name, _old, new)) = message.body().deserialize::<(String, String, String)>() else {
                return false;
            };
            if !new.is_empty() {
                return false;
            }
            let mut list = held(items);
            let before = list.len();
            list.retain(|service| !owned_by(service, &name));
            list.len() != before
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn network_applets_are_known_by_id_or_command() {
        assert!(super::network(Some("nm-applet"), None));
        assert!(super::network(None, Some("iwgtk")));
        assert!(super::network(Some("NM-Applet"), Some("python3")));
        assert!(!super::network(Some("blueman"), Some("blueman-applet")));
        assert!(!super::network(None, None));
    }

    use super::*;

    struct Flood;

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl Flood {
        #[zbus(property)]
        fn id(&self) -> String {
            "flood".to_string()
        }

        #[zbus(property)]
        fn title(&self) -> String {
            "Flood".to_string()
        }
    }

    #[test]
    fn a_flood_of_signals_leaves_the_tray_answering() {
        use crate::keep::tests::{bus, until};
        use std::time::Duration;

        let bus = bus();
        let service = Service {
            address: Some(bus.address.clone()),
            ..Service::new("drifter-tray", WATCHER, WATCHER_PATH)
        };
        let (_tray, updates) = start_on(service).unwrap();
        std::thread::spawn(move || while updates.recv().is_ok() {});

        let item = zbus::blocking::connection::Builder::address(bus.address.as_str())
            .map(|builder| builder.method_timeout(Duration::from_secs(2)))
            .and_then(|builder| builder.serve_at("/StatusNotifierItem", Flood))
            .and_then(|builder| builder.build())
            .unwrap();
        let register = || {
            item.call_method(Some(WATCHER), WATCHER_PATH, Some(WATCHER), "RegisterStatusNotifierItem", &("/StatusNotifierItem",))
                .is_ok()
        };
        assert!(until(Duration::from_secs(5), register), "the item registers");

        for _ in 0..2000 {
            item.emit_signal(None::<&str>, "/StatusNotifierItem", ITEM, "NewIcon", &()).unwrap();
            item.emit_signal(None::<&str>, "/", "org.drifter.Noise1", "Hum", &()).unwrap();
        }

        let me = format!("{}/StatusNotifierItem", item.unique_name().unwrap());
        let listed = || {
            item.call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(WATCHER, "RegisteredStatusNotifierItems"),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize::<zbus::zvariant::OwnedValue>().ok())
            .and_then(|value| Vec::<String>::try_from(value).ok())
            .is_some_and(|items| items == [me.clone()])
        };
        assert!(until(Duration::from_secs(10), listed), "the watcher still answers after the flood");
    }

    #[test]
    fn a_tray_tip_never_shows_a_bus_name() {
        let bare = || Label {
            tip: None,
            title: None,
            id_name: None,
            comm_name: None,
            id: None,
            comm: None,
            service: ":1.87/StatusNotifierItem".to_string(),
        };
        assert_eq!(label(Label { tip: Some("Volume".into()), title: Some("x".into()), ..bare() }), "Volume");
        assert_eq!(label(Label { title: Some("Network".into()), ..bare() }), "Network");
        assert_eq!(label(Label { id: Some("nm-applet".into()), id_name: Some("Network Manager".into()), ..bare() }), "Network Manager");
        assert_eq!(label(Label { id: Some("blueman_applet".into()), ..bare() }), "Blueman Applet");
        assert_eq!(label(Label { comm: Some("udiskie".into()), ..bare() }), "udiskie");
        assert_eq!(label(bare()), ":1.87/StatusNotifierItem", "only when nothing else is known");
    }

    #[test]
    fn a_name_that_leaves_takes_only_its_own_items() {
        assert!(owned_by(":1.4/StatusNotifierItem", ":1.4"));
        assert!(owned_by(":1.4", ":1.4"));
        assert!(!owned_by(":1.40/StatusNotifierItem", ":1.4"));
        assert!(!owned_by(":1.41", ":1.4"));
        assert!(!owned_by("org.kde.StatusNotifierItem-12-1", "org.kde"));
    }
}
