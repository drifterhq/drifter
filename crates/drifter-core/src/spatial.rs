pub const MIX: (u32, u32) = (0, 100);
pub const STEP: f64 = 0.02;
pub const BUS: &str = "drifter.pan.";
pub const BUS_LABEL: &str = "Drifter pan";
const OUT: &str = ".out";
const STEREO: [&str; 2] = ["FL", "FR"];

pub const QUIET_APPS: [&str; 22] = [
    "spotify",
    "com.spotify.Client",
    "rhythmbox",
    "org.gnome.Rhythmbox3",
    "lollypop",
    "org.gnome.Lollypop",
    "elisa",
    "org.kde.elisa",
    "amberol",
    "io.bassi.Amberol",
    "strawberry",
    "org.strawberrymusicplayer.strawberry",
    "audacious",
    "clementine",
    "org.clementine_player.Clementine",
    "cmus",
    "org.gnome.Music",
    "quodlibet",
    "io.github.quodlibet.QuodLibet",
    "deadbeef",
    "tauon",
    "com.github.neithern.g4music",
];

pub fn quiet_apps() -> Vec<String> {
    QUIET_APPS.iter().map(|app| app.to_string()).collect()
}

fn plain(word: &str) -> String {
    let word = word.trim().to_lowercase();
    word.strip_suffix(".desktop").map(str::to_string).unwrap_or(word)
}

pub fn ignored(list: &[String], app: &str, binary: &str, name: &str) -> bool {
    let app = plain(app);
    let tail = app.rsplit('.').next().unwrap_or(&app).to_string();
    let names = [app.clone(), tail, plain(binary), plain(name)];
    list.iter()
        .map(|each| plain(each))
        .filter(|each| !each.is_empty())
        .any(|each| names.iter().any(|name| !name.is_empty() && *name == each))
}

pub fn same_app(app: &str, binary: &str, name: &str) -> bool {
    !plain(app).is_empty() && ignored(&[binary.to_string(), name.to_string()], app, "", "")
}

pub fn pan(center: f64, width: f64) -> f64 {
    if width <= 0.0 {
        return 0.0;
    }
    ((center - width / 2.0) / (width / 2.0)).clamp(-1.0, 1.0)
}

pub fn gains(pan: f64, mix: f64) -> (f64, f64) {
    let p = (pan * mix.clamp(0.0, 1.0)).clamp(-1.0, 1.0);
    let angle = (p + 1.0) * std::f64::consts::FRAC_PI_4;
    let (left, right) = (angle.cos(), angle.sin());
    let most = left.max(right);
    (left / most, right / most)
}

pub fn moved(was: (f64, f64), now: (f64, f64)) -> bool {
    (was.0 - now.0).abs() > STEP || (was.1 - now.1).abs() > STEP
}

pub fn linear(gain: f64) -> f64 {
    gain.clamp(0.0, 1.0).powi(3)
}

pub fn heard(level: f64) -> f64 {
    level.max(0.0).cbrt()
}

pub fn bus_name(stream: u32) -> String {
    format!("{BUS}{stream}")
}

pub fn bus_out(stream: u32) -> String {
    format!("{BUS}{stream}{OUT}")
}

pub fn balance_of(volumes: &[f64]) -> (f64, f64) {
    let level = volumes.iter().copied().fold(0.0, f64::max);
    match volumes {
        [left, right] if level > 0.0 => (heard(left / level), heard(right / level)),
        _ => (1.0, 1.0),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Direct,
    Bus,
    Plain,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stream {
    pub id: u32,
    pub pids: Vec<u32>,
    pub binary: String,
    pub name: String,
    pub source: Vec<String>,
    pub ports: Vec<String>,
    pub volumes: Vec<f64>,
    pub target: Option<String>,
}

fn stereo(channels: &[String]) -> bool {
    channels.iter().map(String::as_str).eq(STEREO)
}

impl Stream {
    pub fn way(&self) -> Way {
        if stereo(&self.source) {
            return Way::Direct;
        }
        let free = match &self.target {
            None => true,
            Some(target) => *target == bus_name(self.id),
        };
        match self.source.len() > 1 && stereo(&self.ports) && free {
            true => Way::Bus,
            false => Way::Plain,
        }
    }

    pub fn level(&self) -> f64 {
        match self.volumes.is_empty() {
            true => 1.0,
            false => self.volumes.iter().copied().fold(0.0, f64::max),
        }
    }

    pub fn balance(&self) -> (f64, f64) {
        balance_of(&self.volumes)
    }

    pub fn panned(&self, gains: (f64, f64)) -> [f64; 2] {
        let level = self.level();
        [level * linear(gains.0), level * linear(gains.1)]
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bus {
    pub sink: Option<u32>,
    pub out: Option<(u32, Vec<f64>)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Graph {
    pub streams: Vec<Stream>,
    pub buses: std::collections::HashMap<u32, Bus>,
}

static NOTHING: serde_json::Value = serde_json::Value::Null;

fn props(object: &serde_json::Value) -> &serde_json::Value {
    object.pointer("/info/props").unwrap_or(&NOTHING)
}

fn number(value: &serde_json::Value) -> Option<u32> {
    match value.as_u64() {
        Some(n) => u32::try_from(n).ok(),
        None => value.as_str()?.trim().parse().ok(),
    }
}

fn word(props: &serde_json::Value, key: &str) -> String {
    props.get(key).and_then(serde_json::Value::as_str).unwrap_or("").to_string()
}

fn words(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|list| list.iter().filter_map(|each| each.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn levels(object: &serde_json::Value) -> Vec<f64> {
    object
        .pointer("/info/params/Props/0/channelVolumes")
        .and_then(serde_json::Value::as_array)
        .map(|list| list.iter().filter_map(serde_json::Value::as_f64).collect())
        .unwrap_or_default()
}

pub fn read_graph(text: &str) -> Graph {
    let Ok(serde_json::Value::Array(objects)) = serde_json::from_str::<serde_json::Value>(text) else {
        return Graph::default();
    };
    let is = |object: &serde_json::Value, kind: &str| {
        object.get("type").and_then(serde_json::Value::as_str).is_some_and(|name| name.ends_with(kind))
    };
    let mut clients = std::collections::HashMap::new();
    let mut targets = std::collections::HashMap::new();
    for object in &objects {
        if is(object, ":Client")
            && let Some(id) = object.get("id").and_then(number)
        {
            clients.insert(id, props(object));
        }
        if is(object, ":Metadata") {
            let entries = object.get("metadata").and_then(serde_json::Value::as_array);
            for entry in entries.into_iter().flatten() {
                let aimed = entry.get("key").and_then(serde_json::Value::as_str) == Some("target.object");
                let to = entry.get("value").and_then(serde_json::Value::as_str);
                if let (true, Some(subject), Some(to)) = (aimed, entry.get("subject").and_then(number), to) {
                    targets.insert(subject, to.to_string());
                }
            }
        }
    }
    let mut graph = Graph::default();
    for object in &objects {
        let Some(id) = object.get("id").and_then(number).filter(|_| is(object, ":Node")) else {
            continue;
        };
        let own = props(object);
        let node = word(own, "node.name");
        if let Some(rest) = node.strip_prefix(BUS) {
            let (digits, out) = match rest.strip_suffix(OUT) {
                Some(digits) => (digits, true),
                None => (rest, false),
            };
            if let Ok(stream) = digits.parse::<u32>() {
                let bus = graph.buses.entry(stream).or_default();
                match out {
                    true => bus.out = Some((id, levels(object))),
                    false => bus.sink = Some(id),
                }
            }
            continue;
        }
        if word(own, "media.class") != "Stream/Output/Audio" {
            continue;
        }
        let client = own.get("client.id").and_then(number).and_then(|id| clients.get(&id).copied()).unwrap_or(&NOTHING);
        let mut pids: Vec<u32> = Vec::new();
        for found in [
            own.get("application.process.id"),
            client.get("application.process.id"),
            client.get("pipewire.sec.pid"),
        ] {
            if let Some(pid) = found.and_then(number).filter(|pid| !pids.contains(pid)) {
                pids.push(pid);
            }
        }
        let first = |choices: [String; 3]| choices.into_iter().find(|each| !each.is_empty()).unwrap_or_default();
        let source = match object.pointer("/info/params/Format/0/position") {
            Some(position) => words(Some(position)),
            None => words(object.pointer("/info/params/EnumFormat/0/position")),
        };
        graph.streams.push(Stream {
            id,
            pids,
            binary: first([
                word(own, "application.process.binary"),
                word(client, "application.process.binary"),
                String::new(),
            ]),
            name: first([word(own, "application.name"), word(client, "application.name"), node]),
            source,
            ports: words(object.pointer("/info/params/PortConfig/0/format/position")),
            volumes: levels(object),
            target: targets.get(&id).cloned(),
        });
    }
    graph
}

pub fn parent(stat: &str) -> Option<u32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRAPH: &str = r#"[
{"id":60,"type":"PipeWire:Interface:Client","info":{"props":{"application.name":"VLC media player (LibVLC 3.0.24)","application.process.binary":"vlc","application.process.id":964161,"pipewire.sec.pid":964161}}},
{"id":78,"type":"PipeWire:Interface:Client","info":{"props":{"application.name":"Firefox","application.process.binary":"firefox","application.process.id":449730,"pipewire.sec.pid":2128}}},
{"id":40,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
 {"subject":0,"key":"default.audio.sink","type":"Spa:String:JSON","value":{"name":"alsa_output.hdmi-stereo"}},
 {"subject":87,"key":"target.object","type":"","value":"drifter.pan.87"}]},
{"id":61,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"alsa_output.hdmi-stereo","media.class":"Audio/Sink"},"params":{"Props":[{"channelVolumes":[0.5,0.5]}]}}},
{"id":90,"type":"PipeWire:Interface:Node","info":{"props":{"application.name":"Firefox","application.process.binary":"firefox","application.process.id":449730,"client.id":78,"media.class":"Stream/Output/Audio","node.name":"Firefox"},
 "params":{"Props":[{"volume":1.0,"channelVolumes":[1.0,0.125]}],"Format":[{"channels":2,"position":["FL","FR"]}],"PortConfig":[{"direction":"Output","format":{"channels":2,"position":["FL","FR"]}}]}}},
{"id":87,"type":"PipeWire:Interface:Node","info":{"props":{"client.id":60,"media.class":"Stream/Output/Audio","media.role":"Video","node.name":"VLC media player (LibVLC 3.0.24)"},
 "params":{"Props":[{"volume":1.0,"channelVolumes":[1.0,1.0]}],"Format":[{"channels":6,"position":["FC","FL","FR","SL","SR","LFE"]}],"PortConfig":[{"direction":"Output","format":{"channels":2,"position":["FL","FR"]}}]}}},
{"id":98,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"drifter.pan.87","media.class":"Audio/Sink"},"params":{"Props":[{"channelVolumes":[1.0,1.0]}]}}},
{"id":97,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"drifter.pan.87.out","media.class":"Stream/Output/Audio"},"params":{"Props":[{"channelVolumes":[1.0,0.2]}],"Format":[{"position":["FL","FR"]}]}}}
]"#;

    fn near(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    fn stream(source: &[&str], ports: &[&str]) -> Stream {
        Stream {
            id: 7,
            source: source.iter().map(|each| each.to_string()).collect(),
            ports: ports.iter().map(|each| each.to_string()).collect(),
            ..Stream::default()
        }
    }

    #[test]
    fn a_window_in_the_middle_is_even_and_the_edges_are_full() {
        assert_eq!(pan(960.0, 1920.0), 0.0);
        assert_eq!(pan(1920.0, 1920.0), 1.0);
        assert_eq!(pan(-400.0, 1920.0), -1.0);
        assert_eq!(pan(5000.0, 1920.0), 1.0);
        assert!((pan(1440.0, 1920.0) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn the_near_side_keeps_its_level_and_the_far_side_drops() {
        assert!(near(gains(0.0, 1.0), (1.0, 1.0)));
        let (left, right) = gains(1.0, 1.0);
        assert!(left.abs() < 1e-9 && (right - 1.0).abs() < 1e-9);
        let (left, right) = gains(-0.5, 1.0);
        assert!((left - 1.0).abs() < 1e-9 && right < 0.5 && right > 0.3);
    }

    #[test]
    fn intensity_mixes_the_pan_into_plain_sound() {
        assert!(near(gains(1.0, 0.0), (1.0, 1.0)));
        let half = gains(1.0, 0.5);
        let full = gains(1.0, 1.0);
        assert!(half.0 > full.0 && half.0 < 1.0);
        assert!(near(half, gains(0.5, 1.0)));
    }

    #[test]
    fn small_changes_are_not_sent() {
        assert!(!moved((1.0, 0.5), (1.0, 0.51)));
        assert!(moved((1.0, 0.5), (1.0, 0.53)));
    }

    #[test]
    fn streams_are_read_with_the_program_that_owns_them() {
        let graph = read_graph(GRAPH);
        assert_eq!(graph.streams.len(), 2);
        let fox = &graph.streams[0];
        assert_eq!(fox.id, 90);
        assert_eq!(fox.pids, vec![449730, 2128]);
        assert_eq!((fox.binary.as_str(), fox.name.as_str()), ("firefox", "Firefox"));
        assert_eq!(fox.volumes, vec![1.0, 0.125]);
        assert_eq!(fox.target, None);
        let vlc = &graph.streams[1];
        assert_eq!(vlc.id, 87);
        assert_eq!(vlc.pids, vec![964161]);
        assert_eq!((vlc.binary.as_str(), vlc.name.as_str()), ("vlc", "VLC media player (LibVLC 3.0.24)"));
        assert_eq!(vlc.source, vec!["FC", "FL", "FR", "SL", "SR", "LFE"]);
        assert_eq!(vlc.ports, vec!["FL", "FR"]);
        assert_eq!(vlc.target.as_deref(), Some("drifter.pan.87"));
        assert!(read_graph("pw-dump: no daemon").streams.is_empty());
    }

    #[test]
    fn a_pan_stage_is_found_by_its_name_and_is_not_an_app() {
        let graph = read_graph(GRAPH);
        assert_eq!(graph.buses.len(), 1);
        assert_eq!(graph.buses[&87], Bus { sink: Some(98), out: Some((97, vec![1.0, 0.2])) });
        assert_eq!((bus_name(87).as_str(), bus_out(87).as_str()), ("drifter.pan.87", "drifter.pan.87.out"));
        assert!(graph.streams.iter().all(|stream| !stream.name.starts_with(BUS)));
    }

    #[test]
    fn plain_stereo_pans_itself_and_surround_goes_through_a_stage() {
        let graph = read_graph(GRAPH);
        assert_eq!(graph.streams[0].way(), Way::Direct);
        assert_eq!(graph.streams[1].way(), Way::Bus);
        assert_eq!(stream(&["FC", "FL", "FR", "SL", "SR", "LFE"], &["FL", "FR"]).way(), Way::Bus);
        assert_eq!(stream(&["FR", "FL"], &["FL", "FR"]).way(), Way::Bus);
        assert_eq!(stream(&["MONO"], &["FL", "FR"]).way(), Way::Plain);
        assert_eq!(stream(&["FL", "FR", "FC", "LFE", "RL", "RR"], &["FL", "FR", "FC", "LFE", "RL", "RR"]).way(), Way::Plain);
        assert_eq!(stream(&[], &[]).way(), Way::Plain);
        let moved = Stream {
            target: Some("alsa_output.usb-headset".into()),
            ..stream(&["FC", "FL", "FR"], &["FL", "FR"])
        };
        assert_eq!(moved.way(), Way::Plain);
        let ours = Stream {
            target: Some(bus_name(7)),
            ..stream(&["FC", "FL", "FR"], &["FL", "FR"])
        };
        assert_eq!(ours.way(), Way::Bus);
    }

    #[test]
    fn panning_keeps_the_stream_volume() {
        let fox = &read_graph(GRAPH).streams[0];
        assert_eq!(fox.level(), 1.0);
        assert!(near(fox.balance(), (1.0, 0.5)));
        let quiet = Stream {
            volumes: vec![0.5, 0.5],
            ..stream(&["FL", "FR"], &["FL", "FR"])
        };
        assert_eq!(quiet.panned((1.0, 0.5)), [0.5, 0.0625]);
        assert_eq!(quiet.panned((1.0, 1.0)), [0.5, 0.5]);
        assert!(near(balance_of(&[0.0, 0.0]), (1.0, 1.0)));
        assert!(near(balance_of(&[1.0, 1.0, 1.0]), (1.0, 1.0)));
        assert!((heard(linear(0.37)) - 0.37).abs() < 1e-9);
    }

    #[test]
    fn music_players_are_ignored_by_id_binary_or_name() {
        let list = quiet_apps();
        assert!(ignored(&list, "org.gnome.Rhythmbox3", "", ""));
        assert!(ignored(&list, "", "spotify", ""));
        assert!(ignored(&list, "Spotify.desktop", "", ""));
        assert!(ignored(&["Firefox".to_string()], "", "", "Firefox"));
        assert!(ignored(&["lollypop".to_string()], "org.gnome.Lollypop", "", ""));
        assert!(!ignored(&list, "firefox", "firefox", "Firefox"));
        assert!(!ignored(&[String::new()], "", "", ""));
    }

    #[test]
    fn a_window_and_a_stream_of_one_app_match_by_name() {
        assert!(same_app("vlc", "vlc", "VLC media player (LibVLC 3.0.24)"));
        assert!(same_app("org.videolan.VLC", "vlc", ""));
        assert!(same_app("Firefox", "firefox-bin", "Firefox"));
        assert!(!same_app("", "", ""));
        assert!(!same_app("vlc", "", ""));
        assert!(!same_app("drifter-explorer", "vlc", "VLC media player"));
    }

    #[test]
    fn the_parent_comes_from_proc_stat() {
        assert_eq!(parent("4121 (Web Content) S 4120 4120 4120 0 -1"), Some(4120));
        assert_eq!(parent("77 (a) b) R 12 77"), Some(12));
        assert_eq!(parent("garbage"), None);
    }
}
