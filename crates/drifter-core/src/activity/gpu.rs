use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{memory_words, percent_words};
use crate::lang::{t, tf};

const MIB: f64 = 1024.0 * 1024.0;

pub const DRIVERS: [(&str, &str); 15] = [
    ("nvidia", "NVIDIA"),
    ("nouveau", "NVIDIA"),
    ("amdgpu", "AMD"),
    ("radeon", "AMD"),
    ("i915", "Intel"),
    ("xe", "Intel"),
    ("v3d", "Broadcom"),
    ("panfrost", "Arm Mali"),
    ("panthor", "Arm Mali"),
    ("lima", "Arm Mali"),
    ("msm", "Qualcomm Adreno"),
    ("etnaviv", "Vivante"),
    ("asahi", "Apple"),
    ("tegra", "NVIDIA Tegra"),
    ("powervr", "Imagination PowerVR"),
];

const VIRTUAL: [&str; 4] = ["virtio_gpu", "vmwgfx", "vgem", "vkms"];

const INTEL_HOLDS: [(&str, &str); 8] = [
    ("pl1", "Power limit"),
    ("pl2", "Power limit"),
    ("pl4", "Power limit"),
    ("thermal", "Heat"),
    ("ratl", "Heat"),
    ("vr_thermalert", "Heat"),
    ("prochot", "Heat"),
    ("vr_tdc", "Current limit"),
];

const VIDEO: [&str; 9] = ["video", "video-enhance", "vcs", "vecs", "vpe", "dec", "jpeg", "enc", "enc_1"];
const DECODE: [&str; 2] = ["dec", "jpeg"];
const ENCODE: [&str; 2] = ["enc", "enc_1"];

const NVIDIA_PLAIN: [&str; 46] = [
    "index",
    "name",
    "pci.bus_id",
    "driver_version",
    "vbios_version",
    "pci.device_id",
    "pcie.link.gen.current",
    "pcie.link.gen.max",
    "pcie.link.width.current",
    "pcie.link.width.max",
    "display_attached",
    "display_active",
    "persistence_mode",
    "pstate",
    "fan.speed",
    "temperature.gpu",
    "temperature.gpu.tlimit",
    "temperature.memory",
    "utilization.gpu",
    "utilization.memory",
    "utilization.encoder",
    "utilization.decoder",
    "utilization.jpeg",
    "utilization.ofa",
    "encoder.stats.sessionCount",
    "memory.total",
    "memory.reserved",
    "memory.used",
    "memory.free",
    "power.draw",
    "enforced.power.limit",
    "power.limit",
    "power.default_limit",
    "power.min_limit",
    "power.max_limit",
    "clocks.current.graphics",
    "clocks.current.sm",
    "clocks.current.memory",
    "clocks.current.video",
    "clocks.max.graphics",
    "clocks.max.sm",
    "clocks.max.memory",
    "compute_mode",
    "gsp.mode.current",
    "uuid",
    "serial",
];

const NVIDIA_BASIC: [&str; 10] = [
    "index",
    "name",
    "pci.bus_id",
    "driver_version",
    "utilization.gpu",
    "memory.used",
    "memory.total",
    "temperature.gpu",
    "fan.speed",
    "power.draw",
];

const NVIDIA_HOLDS: [(&str, &str); 10] = [
    ("gpu_idle", "Idle"),
    ("applications_clocks_setting", "App clock setting"),
    ("sw_power_cap", "Power limit"),
    ("hw_slowdown", "Hardware slowdown"),
    ("hw_thermal_slowdown", "Heat (hardware)"),
    ("hw_power_brake_slowdown", "Power brake"),
    ("sw_thermal_slowdown", "Heat"),
    ("sync_boost", "Sync boost"),
    ("board_limit", "Board limit"),
    ("reliability", "Reliability"),
];

const HOLD_LEADS: [&str; 2] = ["clocks_event_reasons", "clocks_throttle_reasons"];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Gauge {
    pub head: String,
    pub big: String,
    pub unit: String,
    pub note: String,
    pub level: Option<f64>,
    pub trace: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct User {
    pub pid: u32,
    pub name: String,
    pub kind: String,
    pub load: Option<f64>,
    pub mem_mb: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Gpu {
    pub slot: String,
    pub name: String,
    pub detail: String,
    pub load: Option<f64>,
    pub memory: Option<(f64, f64)>,
    pub gauges: Vec<Gauge>,
    pub facts: Vec<(String, String)>,
    pub users: Vec<User>,
    pub asleep: bool,
    pub apps_known: bool,
}

impl Gpu {
    pub fn short(&self) -> &str {
        let mut name = self.name.as_str();
        for lead in ["NVIDIA ", "AMD ", "Intel ", "Broadcom ", "Arm ", "Qualcomm ", "Imagination ", "GeForce ", "Radeon "] {
            name = name.strip_prefix(lead).unwrap_or(name);
        }
        name
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Raw {
    pub load: Option<f64>,
    pub memory: Option<(f64, f64)>,
    pub temp: Option<f64>,
    pub temp_limit: Option<f64>,
    pub watts: Option<f64>,
    pub watts_limit: Option<f64>,
    pub fan: Option<f64>,
    pub fan_rpm: Option<f64>,
    pub clock: Option<f64>,
    pub clock_max: Option<f64>,
    pub mem_clock: Option<f64>,
    pub mem_clock_max: Option<f64>,
    pub encode: Option<f64>,
    pub decode: Option<f64>,
    pub video: Option<f64>,
    pub shared: Option<f64>,
    pub borrowed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub dir: PathBuf,
    pub slot: String,
    pub driver: String,
    pub name: String,
    pub ids: Option<(u16, u16)>,
    pub maker: Option<String>,
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Engine {
    pub ns: Option<u64>,
    pub cycles: Option<u64>,
    pub total: Option<u64>,
    pub lanes: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Client {
    pub pid: u32,
    pub driver: String,
    pub node: String,
    pub engines: HashMap<String, Engine>,
    pub mem_kb: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Seen {
    pub load: Option<f64>,
    pub encode: Option<f64>,
    pub decode: Option<f64>,
    pub video: Option<f64>,
    pub mem_mb: Option<f64>,
    pub users: Vec<User>,
    pub known: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Past {
    at: Option<Instant>,
    energy: Option<f64>,
    queues: HashMap<String, (f64, f64)>,
}

pub type Clients = HashMap<(String, String), Client>;

fn mb_words(mb: f64) -> String {
    memory_words((mb * 1024.0).max(0.0) as u64)
}

fn watt_words(watts: f64) -> String {
    match watts >= 100.0 {
        true => format!("{watts:.0}"),
        false => format!("{watts:.1}"),
    }
}

fn whole(value: f64) -> String {
    format!("{}", value.round() as i64)
}

fn of_words(now: Option<f64>, most: Option<f64>, unit: &str) -> Option<String> {
    match (now, most.filter(|most| *most > 0.0)) {
        (Some(now), Some(most)) => Some(tf("{} of {} {}", &[&whole(now), &whole(most), &unit])),
        (Some(now), None) => Some(format!("{} {unit}", whole(now))),
        (None, Some(most)) => Some(tf("up to {} {}", &[&whole(most), &unit])),
        (None, None) => None,
    }
}

fn share(now: f64, most: Option<f64>) -> Option<f64> {
    most.filter(|most| *most > 0.0).map(|most| (now / most).clamp(0.0, 1.0))
}

pub fn gauges(raw: &Raw) -> Vec<Gauge> {
    let mut out = Vec::new();
    if let Some(load) = raw.load {
        out.push(Gauge { head: t("Load").to_string(), big: percent_words(load), trace: Some(load), ..Gauge::default() });
    }
    if let Some((used, total)) = raw.memory.filter(|(_, total)| *total > 0.0) {
        out.push(Gauge {
            head: t("Video memory").to_string(),
            big: mb_words(used),
            note: tf("of {}", &[&mb_words(total)]),
            level: Some((used / total).clamp(0.0, 1.0)),
            ..Gauge::default()
        });
    } else if let Some(used) = raw.shared {
        let note = if raw.borrowed { t("from system memory") } else { "" };
        out.push(Gauge { head: t("Memory in use").to_string(), big: mb_words(used), note: note.to_string(), ..Gauge::default() });
    }
    if let Some(temp) = raw.temp {
        out.push(Gauge {
            head: t("Temperature").to_string(),
            big: whole(temp),
            unit: "°C".to_string(),
            note: raw.temp_limit.map(|limit| tf("limit {}°C", &[&whole(limit)])).unwrap_or_default(),
            level: share(temp, raw.temp_limit),
            ..Gauge::default()
        });
    }
    if let Some(watts) = raw.watts {
        out.push(Gauge {
            head: t("Power").to_string(),
            big: watt_words(watts),
            unit: "W".to_string(),
            note: raw.watts_limit.map(|limit| tf("limit {} W", &[&whole(limit)])).unwrap_or_default(),
            level: share(watts, raw.watts_limit),
            ..Gauge::default()
        });
    }
    match (raw.fan, raw.fan_rpm) {
        (Some(fan), rpm) => out.push(Gauge {
            head: t("Fan").to_string(),
            big: format!("{}%", whole(fan)),
            note: match (rpm, fan <= 0.0) {
                (Some(rpm), _) if rpm > 0.0 => format!("{} rpm", whole(rpm)),
                (_, true) => t("Stopped").to_string(),
                _ => String::new(),
            },
            level: Some((fan / 100.0).clamp(0.0, 1.0)),
            ..Gauge::default()
        }),
        (None, Some(rpm)) => out.push(Gauge { head: t("Fan").to_string(), big: whole(rpm), unit: "rpm".to_string(), ..Gauge::default() }),
        (None, None) => {}
    }
    let mut clock = |head: &str, now: Option<f64>, most: Option<f64>| {
        if let Some(now) = now {
            out.push(Gauge {
                head: t(head).to_string(),
                big: whole(now),
                unit: "MHz".to_string(),
                note: most.filter(|most| *most > 0.0).map(|most| tf("of {} MHz", &[&whole(most)])).unwrap_or_default(),
                level: share(now, most),
                ..Gauge::default()
            });
        }
    };
    clock("Core clock", raw.clock, raw.clock_max);
    clock("Memory clock", raw.mem_clock, raw.mem_clock_max);
    if raw.encode.is_some() || raw.decode.is_some() {
        let (encode, decode) = (raw.encode.unwrap_or(0.0), raw.decode.unwrap_or(0.0));
        out.push(Gauge {
            head: t("Video").to_string(),
            big: percent_words(encode.max(decode)),
            note: tf("encode {} · decode {}", &[&percent_words(encode), &percent_words(decode)]),
            ..Gauge::default()
        });
    } else if let Some(video) = raw.video {
        out.push(Gauge { head: t("Video").to_string(), big: percent_words(video), note: t("decode and encode").to_string(), ..Gauge::default() });
    }
    out
}

pub fn nvidia_fields(help: &str) -> Vec<String> {
    let known: std::collections::HashSet<&str> = help
        .lines()
        .filter(|line| line.starts_with('"'))
        .flat_map(|line| line.split('"').skip(1).step_by(2))
        .collect();
    if known.is_empty() {
        return NVIDIA_BASIC.iter().map(|field| field.to_string()).collect();
    }
    let mut fields: Vec<String> = NVIDIA_PLAIN.iter().filter(|field| known.contains(*field)).map(|field| field.to_string()).collect();
    for (hold, _) in NVIDIA_HOLDS {
        let named = HOLD_LEADS.iter().map(|lead| format!("{lead}.{hold}")).find(|field| known.contains(field.as_str()));
        fields.extend(named);
    }
    fields
}

pub fn pci_slot(bus: &str) -> String {
    let bus = bus.to_lowercase();
    match bus.split_once(':') {
        Some((domain, rest)) if domain.len() > 4 => format!("{}:{rest}", &domain[domain.len() - 4..]),
        _ => bus,
    }
}

fn pci_pair(id: &str) -> Option<(u16, u16)> {
    let hex = id.trim_start_matches("0x");
    if hex.len() != 8 {
        return None;
    }
    let device = u16::from_str_radix(&hex[..4], 16).ok()?;
    let vendor = u16::from_str_radix(&hex[4..], 16).ok()?;
    Some((vendor, device))
}

pub fn nvidia_gpu(fields: &[String], line: &str) -> Option<(u32, Gpu)> {
    let values: Vec<&str> = line.split(',').map(str::trim).collect();
    if values.len() != fields.len() {
        return None;
    }
    let get = |name: &str| -> Option<&str> {
        let at = fields.iter().position(|field| field == name)?;
        Some(values[at]).filter(|value| !value.is_empty() && !value.starts_with('[') && *value != "N/A")
    };
    let num = |name: &str| get(name).and_then(|value| value.parse::<f64>().ok());
    let index: u32 = get("index")?.parse().ok()?;
    let temp = num("temperature.gpu");
    let raw = Raw {
        load: num("utilization.gpu"),
        memory: num("memory.used").zip(num("memory.total")),
        temp,
        temp_limit: temp.zip(num("temperature.gpu.tlimit")).map(|(temp, room)| temp + room),
        watts: num("power.draw"),
        watts_limit: num("enforced.power.limit").or_else(|| num("power.limit")),
        fan: num("fan.speed"),
        fan_rpm: None,
        clock: num("clocks.current.graphics"),
        clock_max: num("clocks.max.graphics"),
        mem_clock: num("clocks.current.memory"),
        mem_clock_max: num("clocks.max.memory"),
        encode: num("utilization.encoder"),
        decode: num("utilization.decoder"),
        ..Raw::default()
    };
    let mut facts: Vec<(String, String)> = Vec::new();
    let mut fact = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            facts.push((t(label).to_string(), value));
        }
    };
    fact("Performance state", get("pstate").map(str::to_string));
    fact("Core clock", of_words(raw.clock, raw.clock_max, "MHz"));
    fact("Shader clock", of_words(num("clocks.current.sm"), num("clocks.max.sm"), "MHz"));
    fact("Memory clock", of_words(raw.mem_clock, raw.mem_clock_max, "MHz"));
    fact("Video clock", of_words(num("clocks.current.video"), None, "MHz"));
    let holds: Vec<(&str, bool)> = NVIDIA_HOLDS
        .iter()
        .filter_map(|(hold, word)| HOLD_LEADS.iter().find_map(|lead| get(&format!("{lead}.{hold}"))).map(|value| (*word, value == "Active")))
        .collect();
    if !holds.is_empty() {
        let active: Vec<&str> = holds.iter().filter(|(_, on)| *on).map(|(word, _)| t(word)).collect();
        fact("Clocks held back by", Some(if active.is_empty() { t("Nothing").to_string() } else { active.join(", ") }));
    }
    fact("Memory in use", raw.memory.map(|(used, _)| mb_words(used)));
    fact("Memory reserved", num("memory.reserved").map(mb_words));
    fact("Memory free", num("memory.free").map(mb_words));
    fact("Memory total", raw.memory.map(|(_, total)| mb_words(total)));
    fact("Memory controller", num("utilization.memory").map(percent_words));
    fact("Power draw", raw.watts.map(|watts| format!("{} W", watt_words(watts))));
    fact("Power limit", raw.watts_limit.map(|watts| format!("{} W", whole(watts))));
    fact(
        "Power limit range",
        num("power.min_limit").zip(num("power.max_limit")).map(|(low, high)| tf("{} to {} W", &[&whole(low), &whole(high)])),
    );
    fact(
        "Default power limit",
        num("power.default_limit").filter(|watts| Some(*watts) != raw.watts_limit).map(|watts| format!("{} W", whole(watts))),
    );
    fact("Temperature", raw.temp.map(|temp| format!("{}°C", whole(temp))));
    fact("Heat limit", raw.temp_limit.map(|limit| format!("{}°C", whole(limit))));
    fact("Memory temperature", num("temperature.memory").map(|temp| format!("{}°C", whole(temp))));
    fact("Fan", raw.fan.map(|fan| format!("{}%", whole(fan))));
    fact(
        "Encoder",
        raw.encode.map(|load| match num("encoder.stats.sessionCount") {
            Some(count) => tf("{} · {} sessions", &[&percent_words(load), &whole(count)]),
            None => percent_words(load),
        }),
    );
    fact("Decoder", raw.decode.map(percent_words));
    fact("JPEG decoder", num("utilization.jpeg").map(percent_words));
    fact("Optical flow", num("utilization.ofa").map(percent_words));
    let link = |gen_name: &str, width: &str| num(gen_name).zip(num(width)).map(|(speed, lanes)| format!("Gen {} x{}", whole(speed), whole(lanes)));
    fact(
        "PCIe link",
        link("pcie.link.gen.current", "pcie.link.width.current").map(|now| match link("pcie.link.gen.max", "pcie.link.width.max") {
            Some(most) if most != now => tf("{}, up to {}", &[&now, &most]),
            _ => now,
        }),
    );
    let slot = get("pci.bus_id").map(pci_slot).unwrap_or_default();
    fact("PCI address", Some(slot.clone()).filter(|slot| !slot.is_empty()));
    fact("Device ID", get("pci.device_id").and_then(pci_pair).map(|(vendor, device)| format!("{vendor:04X}:{device:04X}")));
    fact(
        "Screen",
        get("display_attached").map(|attached| match (attached, get("display_active")) {
            ("Yes", Some("Enabled")) => t("In use").to_string(),
            ("Yes", _) => t("Attached, not in use").to_string(),
            _ => t("None attached").to_string(),
        }),
    );
    fact("Video BIOS", get("vbios_version").map(str::to_string));
    fact("Compute mode", get("compute_mode").map(str::to_string));
    fact("Persistence mode", get("persistence_mode").map(str::to_string));
    fact("GSP firmware", get("gsp.mode.current").map(str::to_string));
    fact("Serial", get("serial").filter(|serial| *serial != "0").map(str::to_string));
    fact("UUID", get("uuid").map(str::to_string));
    Some((
        index,
        Gpu {
            slot,
            name: get("name").unwrap_or("NVIDIA").to_string(),
            detail: get("driver_version").map(|version| tf("Driver {}", &[&format!("NVIDIA {version}")])).unwrap_or_default(),
            load: raw.load,
            memory: raw.memory,
            gauges: gauges(&raw),
            facts,
            apps_known: true,
            ..Gpu::default()
        },
    ))
}

pub fn pmon_columns(header: &str) -> Option<Vec<String>> {
    let columns: Vec<String> = header.trim_start_matches('#').split_whitespace().map(str::to_lowercase).collect();
    columns.iter().any(|column| column == "pid").then_some(columns)
}

pub fn pmon_row(columns: &[String], line: &str) -> Option<(String, Option<(u32, User)>)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let at = |name: &str| columns.iter().position(|column| column == name);
    let get = |name: &str| at(name).and_then(|at| tokens.get(at).copied());
    let time = get("time").unwrap_or_default().to_string();
    let Some(pid) = get("pid").and_then(|pid| pid.parse::<u32>().ok()) else {
        return Some((time, None));
    };
    let index: u32 = get("gpu")?.parse().ok()?;
    let name = at("command").map(|at| tokens.get(at..).unwrap_or_default().join(" ")).unwrap_or_default();
    let kind = match get("type") {
        Some("G") => t("Graphics").to_string(),
        Some("C") => t("Compute").to_string(),
        Some("C+G") => t("Compute and graphics").to_string(),
        other => other.unwrap_or_default().to_string(),
    };
    let number = |name: &str| get(name).and_then(|value| value.parse::<f64>().ok());
    Some((time, Some((index, User { pid, name, kind, load: number("sm"), mem_mb: number("fb") }))))
}

fn text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|text| text.trim_matches(|sign: char| sign.is_whitespace() || sign == '\0').to_string()).filter(|text| !text.is_empty())
}

fn number(path: &Path) -> Option<f64> {
    text(path)?.parse().ok()
}

fn positive(value: Option<f64>) -> Option<f64> {
    value.filter(|value| *value > 0.0)
}

fn event_value(event: &str, key: &str) -> Option<String> {
    event.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('=')).map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

fn hex_pair(pair: &str) -> Option<(u16, u16)> {
    let (left, right) = pair.split_once(':')?;
    Some((u16::from_str_radix(left, 16).ok()?, u16::from_str_radix(right, 16).ok()?))
}

pub fn pci_names(ids: &str, vendor: u16, device: Option<u16>) -> (Option<String>, Option<String>) {
    let (wanted, part) = (format!("{vendor:04x}"), device.map(|device| format!("{device:04x}")));
    let mut maker = None;
    for line in ids.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        match (maker.is_some(), line.starts_with('\t')) {
            (false, false) => {
                if let Some(name) = line.strip_prefix(wanted.as_str()) {
                    maker = Some(name.trim().to_string());
                }
            }
            (false, true) => {}
            (true, false) => break,
            (true, true) => {
                if !line.starts_with("\t\t")
                    && let Some(part) = part.as_deref()
                    && let Some(name) = line[1..].strip_prefix(part)
                {
                    return (maker, Some(name.trim().to_string()));
                }
            }
        }
    }
    (maker, None)
}

pub fn card_name(brand: &str, part: Option<&str>) -> String {
    let Some(part) = part else {
        return match brand.is_empty() {
            true => t("Graphics card").to_string(),
            false => tf("{} graphics", &[&brand]),
        };
    };
    let plain = match (part.rfind('['), part.rfind(']')) {
        (Some(open), Some(close)) if close > open + 1 => &part[open + 1..close],
        _ => part,
    };
    let plain = plain.split(" / ").next().unwrap_or(plain);
    match plain.starts_with(brand) {
        true => plain.to_string(),
        false => format!("{brand} {plain}"),
    }
}

fn brand(driver: &str) -> Option<&'static str> {
    DRIVERS.iter().find(|(name, _)| *name == driver || (*name == "msm" && driver.starts_with("msm"))).map(|(_, brand)| *brand)
}

pub fn chip_name(chips: &[String]) -> Option<String> {
    chips.iter().find_map(|chip| {
        let (maker, part) = chip.split_once(',')?;
        match maker {
            "brcm" => {
                let core = match part {
                    "bcm2835-vc4" | "bcm2835-v3d" | "cygnus-vc4" => "IV",
                    "7268-v3d" | "7278-v3d" => "V",
                    "2711-v3d" | "bcm2711-v3d" => "VI",
                    "2712-v3d" | "bcm2712-v3d" => "VII",
                    _ => return None,
                };
                Some(format!("Broadcom VideoCore {core}"))
            }
            "arm" => {
                let model = part.strip_prefix("mali-")?;
                let plain = model.chars().all(|sign| sign.is_ascii_alphanumeric()) && model.chars().any(|sign| sign.is_ascii_digit());
                plain.then(|| format!("Arm Mali-{}", model.to_uppercase()))
            }
            "qcom" => {
                let model = part.strip_prefix("adreno-")?.split('.').next()?;
                (model.len() == 3 && model.chars().all(|sign| sign.is_ascii_digit())).then(|| format!("Qualcomm Adreno {model}"))
            }
            "apple" => {
                let chip = match part.strip_prefix("agx-")? {
                    "t8103" => "M1",
                    "t8112" => "M2",
                    "t6000" => "M1 Pro",
                    "t6001" => "M1 Max",
                    "t6002" => "M1 Ultra",
                    "t6020" => "M2 Pro",
                    "t6021" => "M2 Max",
                    "t6022" => "M2 Ultra",
                    _ => return None,
                };
                Some(format!("Apple {chip}"))
            }
            "img" => part.strip_prefix("img-").map(|model| format!("Imagination PowerVR {}", model.to_uppercase())),
            _ => None,
        }
    })
}

pub fn amd_name(table: &str, device: u16, revision: u8) -> Option<String> {
    table.lines().filter(|line| !line.starts_with('#')).find_map(|line| {
        let mut parts = line.splitn(3, ',').map(str::trim);
        let (part, step, name) = (parts.next()?, parts.next()?, parts.next()?);
        let hit = u16::from_str_radix(part, 16).ok()? == device && u8::from_str_radix(step, 16).ok()? == revision;
        hit.then(|| name.replace("(TM)", "").split_whitespace().collect::<Vec<_>>().join(" "))
    })
}

pub fn maker_name(raw: &str) -> String {
    if let (Some(open), Some(close)) = (raw.rfind('['), raw.rfind(']'))
        && close > open + 1
    {
        let short = &raw[open + 1..close];
        return short.split('/').next().unwrap_or(short).to_string();
    }
    let name = raw.rsplit(" / ").next().unwrap_or(raw).trim();
    [" Corporation", " Incorporation", " Limited", ", Inc.", " Inc.", " Co., Ltd.", " Co., Ltd", " Company"]
        .iter()
        .find_map(|tail| name.strip_suffix(tail))
        .unwrap_or(name)
        .to_string()
}

pub fn pci_ids() -> String {
    ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"]
        .iter()
        .find_map(|path| std::fs::read(path).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

pub fn cards() -> Vec<Card> {
    cards_in(Path::new("/sys/class/drm"), &pci_ids())
}

pub fn cards_in(root: &Path, ids: &str) -> Vec<Card> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let amd = std::fs::read_to_string("/usr/share/libdrm/amdgpu.ids").unwrap_or_default();
    let mut found: Vec<(u32, Card)> = Vec::new();
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some(at) = file.strip_prefix("card").and_then(|rest| rest.parse::<u32>().ok()) else {
            continue;
        };
        let dir = entry.path();
        let device = dir.join("device");
        let event = std::fs::read_to_string(device.join("uevent")).unwrap_or_default();
        let linked = || std::fs::read_link(device.join("driver")).ok().and_then(|link| link.file_name().map(|name| name.to_string_lossy().into_owned()));
        let Some(driver) = event_value(&event, "DRIVER").or_else(linked) else {
            continue;
        };
        let mut nodes: Vec<String> = std::fs::read_dir(device.join("drm"))
            .map(|nodes| nodes.flatten().map(|node| node.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        if !nodes.contains(&file) {
            nodes.push(file.clone());
        }
        let known = brand(&driver);
        let draws = nodes.iter().any(|node| node.starts_with("renderD")) && !VIRTUAL.contains(&driver.as_str());
        if known.is_none() && !draws {
            continue;
        }
        let slot = event_value(&event, "PCI_SLOT_NAME")
            .map(|slot| slot.to_lowercase())
            .or_else(|| std::fs::canonicalize(&device).ok().and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned())))
            .unwrap_or_else(|| file.clone());
        let pair = event_value(&event, "PCI_ID").as_deref().and_then(hex_pair);
        let part = pair.and_then(|(vendor, part)| pci_names(ids, vendor, Some(part)).1);
        let maker = event_value(&event, "PCI_SUBSYS_ID").as_deref().and_then(hex_pair).and_then(|(vendor, _)| pci_names(ids, vendor, None).0).map(|maker| maker_name(&maker));
        let step = text(&device.join("revision")).and_then(|step| u8::from_str_radix(step.trim_start_matches("0x"), 16).ok());
        let exact = pair.filter(|(vendor, _)| *vendor == 0x1002).zip(step).and_then(|((_, part), step)| amd_name(&amd, part, step));
        let chips: Vec<String> = event
            .lines()
            .filter_map(|line| line.strip_prefix("OF_COMPATIBLE_")?.split_once('='))
            .filter(|(at, _)| *at != "N")
            .map(|(_, chip)| chip.to_string())
            .collect();
        let name = chip_name(&chips).or(exact).unwrap_or_else(|| card_name(known.unwrap_or_default(), part.as_deref()));
        found.push((at, Card { dir, slot, driver, name, ids: pair, maker, nodes }));
    }
    found.sort_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, card)| card).collect()
}

fn hwmon(device: &Path) -> Option<PathBuf> {
    std::fs::read_dir(device.join("hwmon")).ok()?.flatten().map(|entry| entry.path()).next()
}

fn last_mhz(table: &str) -> Option<f64> {
    table
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter_map(|word| word.to_lowercase().trim_end_matches("mhz").parse::<f64>().ok())
        .fold(None, |most: Option<f64>, value| Some(most.map_or(value, |most| most.max(value))))
}

pub fn card_facts(gpu: &mut Gpu, card: &Card) {
    if let Some(maker) = card.maker.as_ref() {
        let label = t("Card maker").to_string();
        if !gpu.facts.iter().any(|(held, _)| *held == label) {
            let at = gpu.facts.iter().position(|(held, _)| held == t("Video BIOS")).unwrap_or(gpu.facts.len());
            gpu.facts.insert(at, (label, maker.clone()));
        }
    }
}

fn asleep(card: &Card) -> bool {
    card.ids.is_some() && text(&card.dir.join("device/power/runtime_status")).as_deref() == Some("suspended")
}

fn fixed_facts(card: &Card) -> Vec<(String, String)> {
    let mut facts = vec![(t(if card.ids.is_some() { "PCI address" } else { "Device" }).to_string(), card.slot.clone())];
    if let Some((vendor, part)) = card.ids {
        facts.push((t("Device ID").to_string(), format!("{vendor:04X}:{part:04X}")));
    }
    if let Some(maker) = card.maker.as_ref() {
        facts.push((t("Card maker").to_string(), maker.clone()));
    }
    facts
}

fn temps(dir: &Path) -> Vec<(String, f64, Option<f64>)> {
    (1..=8)
        .filter_map(|at| {
            let value = number(&dir.join(format!("temp{at}_input")))? / 1000.0;
            let label = text(&dir.join(format!("temp{at}_label"))).unwrap_or_default();
            let limit = ["crit", "emergency", "max"].iter().find_map(|kind| positive(number(&dir.join(format!("temp{at}_{kind}"))))).map(|limit| limit / 1000.0);
            Some((label, value, limit))
        })
        .collect()
}

fn zone(card: &Card) -> Option<(f64, Option<f64>)> {
    if card.ids.is_some() {
        return None;
    }
    let zones: Vec<(String, PathBuf)> = std::fs::read_dir(card.dir.parent()?.parent()?.join("thermal"))
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("thermal_zone"))
        .filter_map(|entry| Some((text(&entry.path().join("type"))?.to_lowercase(), entry.path())))
        .collect();
    let (_, dir) = zones.iter().find(|(kind, _)| kind.contains("gpu")).or_else(|| zones.iter().find(|(kind, _)| kind.starts_with("cpu") || kind.starts_with("soc")))?;
    let temp = number(&dir.join("temp"))? / 1000.0;
    let limit = (0..6)
        .find(|at| text(&dir.join(format!("trip_point_{at}_type"))).as_deref() == Some("critical"))
        .and_then(|at| positive(number(&dir.join(format!("trip_point_{at}_temp")))))
        .map(|limit| limit / 1000.0);
    Some((temp, limit))
}

fn devfreq(card: &Card, device: &Path) -> Option<PathBuf> {
    let first = |dir: PathBuf, word: &str| std::fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path()).find(|path| path.file_name().is_some_and(|name| name.to_string_lossy().contains(word)));
    first(device.join("devfreq"), "").or_else(|| match card.ids {
        Some(_) => None,
        None => first(card.dir.parent()?.parent()?.join("devfreq"), "gpu"),
    })
}

fn queue_load(device: &Path, past: &mut Past) -> Option<f64> {
    let table = text(&device.join("gpu_stats"))?;
    let mut most: Option<f64> = None;
    let mut fresh = HashMap::new();
    for line in table.lines() {
        let mut words = line.split_whitespace();
        let (Some(queue), Some(stamp), Some(_), Some(run)) = (words.next(), words.next(), words.next(), words.next()) else {
            continue;
        };
        let (Ok(stamp), Ok(run)) = (stamp.parse::<f64>(), run.parse::<f64>()) else {
            continue;
        };
        if ["cpu", "cache_clean"].contains(&queue) {
            continue;
        }
        if let Some((old_stamp, old_run)) = past.queues.get(queue)
            && stamp > *old_stamp
        {
            let busy = ((run - old_run) / (stamp - old_stamp) * 100.0).clamp(0.0, 100.0);
            most = Some(most.map_or(busy, |most| most.max(busy)));
        }
        fresh.insert(queue.to_string(), (stamp, run));
    }
    past.queues = fresh;
    most
}

fn generation(speed: &str) -> Option<u32> {
    let rate: f64 = speed.trim().split(|sign: char| !(sign.is_ascii_digit() || sign == '.')).next()?.parse().ok()?;
    [(2.5, 1), (5.0, 2), (8.0, 3), (16.0, 4), (32.0, 5), (64.0, 6)].iter().find(|(at, _)| (rate - at).abs() < 0.1).map(|(_, generation)| *generation)
}

fn link_words(generation: u32, lanes: f64) -> String {
    format!("Gen {generation} x{}", whole(lanes))
}

fn pcie_link(device: &Path) -> Option<String> {
    let table = text(&device.join("pp_dpm_pcie")).unwrap_or_default();
    if let Some(line) = table.lines().find(|line| line.contains('*')) {
        let mut words = line.split_whitespace().skip(1);
        let rate = generation(words.next()?)?;
        let lanes: f64 = words.next()?.trim_start_matches('x').parse().ok()?;
        return Some(link_words(rate, lanes));
    }
    let mut spot = std::fs::canonicalize(device).ok()?;
    let vendor = text(&spot.join("vendor"))?;
    let mut climbed = false;
    for _ in 0..2 {
        let Some(above) = spot.parent().map(Path::to_path_buf) else {
            break;
        };
        let bridge = text(&above.join("class")).is_some_and(|class| class.starts_with("0x0604"));
        if !bridge || text(&above.join("vendor")).as_deref() != Some(vendor.as_str()) {
            break;
        }
        spot = above;
        climbed = true;
    }
    if vendor == "0x8086" && !climbed {
        return None;
    }
    let read = |speed: &str, width: &str| {
        let rate = generation(&text(&spot.join(speed))?)?;
        let lanes = number(&spot.join(width)).filter(|lanes| *lanes > 0.0 && *lanes <= 32.0)?;
        Some(link_words(rate, lanes))
    };
    let now = read("current_link_speed", "current_link_width")?;
    Some(match read("max_link_speed", "max_link_width") {
        Some(most) if most != now => tf("{}, up to {}", &[&now, &most]),
        _ => now,
    })
}

fn held_back(card: &Card, device: &Path) -> Option<String> {
    let spots = [(card.dir.join("gt/gt0"), "throttle_reason_"), (device.join("tile0/gt0/freq0/throttle"), "reason_")];
    let (dir, lead) = spots.iter().find(|(dir, lead)| dir.join(format!("{lead}pl1")).exists())?;
    let mut active: Vec<&str> = Vec::new();
    for (name, word) in INTEL_HOLDS {
        let on = number(&dir.join(format!("{lead}{name}"))).is_some_and(|on| on > 0.0);
        if on && !active.contains(&t(word)) {
            active.push(t(word));
        }
    }
    Some(if active.is_empty() { t("Nothing").to_string() } else { active.join(", ") })
}

fn profile(device: &Path) -> Option<String> {
    let table = text(&device.join("pp_power_profile_mode"))?;
    let line = table.lines().skip(1).find(|line| line.contains('*'))?;
    let name = line.split_whitespace().nth(1)?.trim_end_matches(':').trim_end_matches('*');
    let words: Vec<String> = name
        .split('_')
        .filter(|word| !word.is_empty())
        .enumerate()
        .map(|(at, word)| match (word.len() <= 2, at) {
            (true, _) => word.to_uppercase(),
            (false, 0) => format!("{}{}", &word[..1].to_uppercase(), word[1..].to_lowercase()),
            (false, _) => word.to_lowercase(),
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

fn put(facts: &mut Vec<(String, String)>, label: &str, value: Option<String>) {
    if let Some(value) = value {
        facts.push((t(label).to_string(), value));
    }
}

pub fn sysfs_gpu(card: &Card, seen: Option<&Seen>, past: &mut Past, now: Instant) -> Gpu {
    let device = card.dir.join("device");
    let quiet = ["radeon", "lima", "nvidia"].contains(&card.driver.as_str());
    let mut gpu = Gpu {
        slot: card.slot.clone(),
        name: card.name.clone(),
        detail: tf("Driver {}", &[&card.driver]),
        apps_known: !quiet || seen.is_some_and(|seen| seen.known),
        ..Gpu::default()
    };
    if asleep(card) {
        *past = Past::default();
        gpu.asleep = true;
        gpu.detail = format!("{} · {}", gpu.detail, t("Asleep"));
        gpu.facts.push((t("Power state").to_string(), t("Asleep").to_string()));
        gpu.facts.extend(fixed_facts(card));
        return gpu;
    }
    let monitor = hwmon(&device);
    let mon = |name: &str| monitor.as_ref().and_then(|dir| number(&dir.join(name)));
    let dev = |name: &str| number(&device.join(name));
    let top = |name: &str| number(&card.dir.join(name));
    let tile = |name: &str| number(&device.join("tile0/gt0/freq0").join(name));
    let scaler = devfreq(card, &device);
    let scale = |name: &str| scaler.as_ref().and_then(|dir| number(&dir.join(name))).map(|hz| hz / 1e6);
    let heat = monitor.as_ref().map(|dir| temps(dir)).unwrap_or_default();
    let main_heat = ["edge", "pkg", ""].iter().find_map(|label| heat.iter().position(|(held, _, _)| held == label)).or((!heat.is_empty()).then_some(0));
    let chip_heat = if heat.is_empty() { zone(card) } else { None };
    let energy = positive(mon("energy1_input")).or_else(|| mon("energy2_input"));
    let span = past.at.map(|then| now.duration_since(then).as_secs_f64()).filter(|span| *span > 0.05);
    let drawn = energy.zip(past.energy).zip(span).map(|((new, old), span)| (new - old) / 1e6 / span).filter(|watts| (0.0..2000.0).contains(watts));
    past.energy = energy;
    past.at = Some(now);
    let queued = queue_load(&device, past);
    let fans: Vec<f64> = (1..=4).filter_map(|at| mon(&format!("fan{at}_input"))).collect();
    let memory = dev("mem_info_vram_used").zip(dev("mem_info_vram_total")).map(|(used, total)| (used / MIB, total / MIB)).filter(|(_, total)| *total > 0.0);
    let raw = Raw {
        load: dev("gpu_busy_percent").or(queued).or_else(|| seen.and_then(|seen| seen.load)),
        memory,
        shared: seen.filter(|_| memory.is_none()).and_then(|seen| seen.mem_mb),
        borrowed: card.ids.is_none() || card.slot.ends_with(":00:02.0"),
        temp: main_heat.map(|at| heat[at].1).or(chip_heat.map(|(temp, _)| temp)),
        temp_limit: main_heat.and_then(|at| heat[at].2).or(chip_heat.and_then(|(_, limit)| limit)),
        watts: mon("power1_average").or_else(|| mon("power1_input")).map(|value| value / 1e6).or(drawn),
        watts_limit: positive(["power1_cap", "power1_max", "power2_cap", "power2_max"].iter().find_map(|name| mon(name)).map(|value| value / 1e6)),
        fan: mon("pwm1").map(|value| value / positive(mon("pwm1_max")).unwrap_or(255.0) * 100.0),
        fan_rpm: fans.iter().copied().reduce(f64::max),
        clock: mon("freq1_input")
            .map(|value| value / 1e6)
            .or_else(|| positive(top("gt_act_freq_mhz")))
            .or_else(|| top("gt_cur_freq_mhz"))
            .or_else(|| positive(tile("act_freq")))
            .or_else(|| tile("cur_freq"))
            .or_else(|| scale("cur_freq")),
        clock_max: text(&device.join("pp_dpm_sclk"))
            .and_then(|table| last_mhz(&table))
            .or_else(|| top("gt_RP0_freq_mhz"))
            .or_else(|| top("gt_max_freq_mhz"))
            .or_else(|| tile("rp0_freq"))
            .or_else(|| tile("max_freq"))
            .or_else(|| scale("max_freq")),
        mem_clock: mon("freq2_input").map(|value| value / 1e6),
        mem_clock_max: text(&device.join("pp_dpm_mclk")).and_then(|table| last_mhz(&table)),
        encode: seen.and_then(|seen| seen.encode),
        decode: seen.and_then(|seen| seen.decode),
        video: dev("vcn_busy_percent").or_else(|| seen.and_then(|seen| seen.video)),
    };
    let facts = &mut gpu.facts;
    let mhz = |value: f64| format!("{} MHz", whole(value));
    let range = |low: Option<f64>, high: Option<f64>| low.zip(high).map(|(low, high)| tf("{} to {} MHz", &[&whole(low), &whole(high)]));
    let degrees = |value: f64| format!("{}°C", whole(value));
    put(facts, "Core clock", of_words(raw.clock, raw.clock_max, "MHz"));
    put(
        facts,
        "Clock range in use",
        range(top("gt_min_freq_mhz").or_else(|| tile("min_freq")).or_else(|| scale("min_freq")), top("gt_max_freq_mhz").or_else(|| tile("max_freq")).or_else(|| scale("max_freq"))),
    );
    put(facts, "Hardware clock range", range(top("gt_RPn_freq_mhz").or_else(|| tile("rpn_freq")), top("gt_RP0_freq_mhz").or_else(|| tile("rp0_freq"))));
    put(facts, "Boost clock", top("gt_boost_freq_mhz").map(mhz));
    put(facts, "Efficient clock", top("gt_RP1_freq_mhz").or_else(|| tile("rpe_freq")).map(mhz));
    put(facts, "Clock governor", scaler.as_ref().and_then(|dir| text(&dir.join("governor"))));
    put(facts, "Clocks held back by", held_back(card, &device));
    put(facts, "Memory clock", of_words(raw.mem_clock, raw.mem_clock_max, "MHz"));
    put(facts, "Performance level", text(&device.join("power_dpm_force_performance_level")));
    put(facts, "Power mode", text(&device.join("power_dpm_state")));
    put(facts, "Power profile", profile(&device));
    put(facts, "Memory in use", raw.memory.map(|(used, _)| used).or(raw.shared).map(mb_words));
    put(facts, "Memory total", raw.memory.map(|(_, total)| mb_words(total)));
    put(
        facts,
        "Shared memory",
        dev("mem_info_gtt_used").zip(positive(dev("mem_info_gtt_total"))).map(|(used, total)| tf("{} of {}", &[&mb_words(used / MIB), &mb_words(total / MIB)])),
    );
    put(facts, "Memory controller", dev("mem_busy_percent").map(percent_words));
    put(facts, "Memory maker", text(&device.join("mem_info_vram_vendor")));
    put(facts, "Video engine", raw.video.map(percent_words));
    put(facts, "Encoder", raw.encode.map(percent_words));
    put(facts, "Decoder", raw.decode.map(percent_words));
    put(facts, "Power draw", raw.watts.map(|watts| format!("{} W", watt_words(watts))));
    put(facts, "Power limit", raw.watts_limit.map(|watts| format!("{} W", whole(watts))));
    put(
        facts,
        "Power limit range",
        mon("power1_cap_min").zip(positive(mon("power1_cap_max"))).map(|(low, high)| tf("{} to {} W", &[&whole(low / 1e6), &whole(high / 1e6)])),
    );
    put(
        facts,
        "Default power limit",
        positive(mon("power1_cap_default")).map(|watts| watts / 1e6).filter(|watts| Some(*watts) != raw.watts_limit).map(|watts| format!("{} W", whole(watts))),
    );
    put(facts, "Temperature", raw.temp.map(degrees));
    put(facts, "Heat limit", raw.temp_limit.map(degrees));
    for (at, (label, temp, _)) in heat.iter().enumerate() {
        match (Some(at) == main_heat, label.as_str()) {
            (false, "junction") => put(facts, "Hot spot", Some(degrees(*temp))),
            (false, "mem" | "vram") => put(facts, "Memory temperature", Some(degrees(*temp))),
            _ => {}
        }
    }
    let turns = fans.iter().map(|rpm| whole(*rpm)).collect::<Vec<_>>().join(", ");
    put(
        facts,
        "Fan",
        match (raw.fan, fans.is_empty()) {
            (Some(fan), false) => Some(format!("{turns} rpm · {}%", whole(fan))),
            (None, false) => Some(format!("{turns} rpm")),
            (Some(fan), true) => Some(format!("{}%", whole(fan))),
            (None, true) => None,
        },
    );
    put(facts, "Voltage", ["in0_input", "in1_input"].iter().find_map(|name| mon(name).filter(|value| *value >= 100.0)).map(|value| format!("{:.3} V", value / 1000.0)));
    put(facts, "PCIe link", pcie_link(&device));
    facts.extend(fixed_facts(card));
    put(facts, "Video BIOS", text(&device.join("vbios_version")));
    put(facts, "Serial", text(&device.join("serial_number")));
    if card.ids.is_none() {
        put(facts, "Board", text(Path::new("/proc/device-tree/model")));
    }
    put(facts, "Kernel", text(Path::new("/proc/sys/kernel/osrelease")));
    gpu.load = raw.load;
    gpu.memory = raw.memory;
    gpu.gauges = gauges(&raw);
    gpu.users = seen.map(|seen| seen.users.clone()).unwrap_or_default();
    gpu
}

fn size_kb(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let number: f64 = parts.next()?.parse().ok()?;
    let kb = match parts.next() {
        Some("KiB") => number,
        Some("MiB") => number * 1024.0,
        Some("GiB") => number * 1024.0 * 1024.0,
        _ => number / 1024.0,
    };
    Some(kb as u64)
}

pub fn parse_fdinfo(text: &str) -> Option<(String, Client)> {
    let mut client = Client::default();
    let mut id = None;
    let mut sizes: [u64; 3] = [0; 3];
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let count = || value.split_whitespace().next().and_then(|word| word.parse::<u64>().ok());
        if key == "drm-driver" {
            client.driver = value.to_string();
        } else if key == "drm-client-id" {
            id = Some(value.to_string());
        } else if let Some(engine) = key.strip_prefix("drm-engine-capacity-") {
            client.engines.entry(engine.to_string()).or_default().lanes = count().unwrap_or(1);
        } else if let Some(engine) = key.strip_prefix("drm-engine-") {
            client.engines.entry(engine.to_string()).or_default().ns = count();
        } else if let Some(engine) = key.strip_prefix("drm-total-cycles-") {
            client.engines.entry(engine.to_string()).or_default().total = count();
        } else if let Some(engine) = key.strip_prefix("drm-cycles-") {
            client.engines.entry(engine.to_string()).or_default().cycles = count();
        } else if let Some(at) = ["drm-resident-", "drm-total-", "drm-memory-"].iter().position(|lead| key.starts_with(lead)) {
            sizes[at] += size_kb(value).unwrap_or(0);
        }
    }
    if client.driver.is_empty() {
        return None;
    }
    client.mem_kb = sizes.into_iter().find(|size| *size > 0).unwrap_or(0);
    Some((id?, client))
}

pub fn read_clients() -> Clients {
    let mut clients = Clients::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return clients;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for file in files.flatten() {
            let Some(node) = std::fs::read_link(file.path()).ok().and_then(|link| link.strip_prefix("/dev/dri").ok().map(|node| node.to_string_lossy().into_owned())) else {
                continue;
            };
            let Some((id, mut client)) = std::fs::read_to_string(entry.path().join("fdinfo").join(file.file_name())).ok().and_then(|text| parse_fdinfo(&text)) else {
                continue;
            };
            client.pid = pid;
            client.node = node;
            clients.entry((client.driver.clone(), id)).or_insert(client);
        }
    }
    clients
}

fn spent(now: &Engine, was: &Engine, window: f64) -> Option<f64> {
    let lanes = now.lanes.max(1) as f64;
    if let (Some(new), Some(old)) = (now.ns, was.ns) {
        return Some(new.saturating_sub(old) as f64 / window / lanes * 100.0);
    }
    let ticks = now.total?.saturating_sub(was.total?);
    (ticks > 0).then_some(now.cycles?.saturating_sub(was.cycles?) as f64 / ticks as f64 / lanes * 100.0)
}

pub fn usage(card: &Card, before: &Clients, now: &Clients, seconds: f64) -> Seen {
    let window = seconds.max(0.05) * 1e9;
    let mut whole_card: HashMap<&str, f64> = HashMap::new();
    let mut each: HashMap<u32, (HashMap<&str, f64>, u64)> = HashMap::new();
    let mut seen = Seen::default();
    for (key, client) in now {
        if !card.nodes.contains(&client.node) {
            continue;
        }
        seen.known = true;
        let held = each.entry(client.pid).or_default();
        held.1 += client.mem_kb;
        let Some(was) = before.get(key) else {
            continue;
        };
        for (name, engine) in &client.engines {
            let Some(busy) = was.engines.get(name).and_then(|old| spent(engine, old, window)) else {
                continue;
            };
            *whole_card.entry(name.as_str()).or_default() += busy;
            *held.0.entry(name.as_str()).or_default() += busy;
        }
    }
    let most = |engines: &HashMap<&str, f64>, pick: &dyn Fn(&str) -> bool| engines.iter().filter(|(name, _)| pick(name)).map(|(_, busy)| busy.min(100.0)).reduce(f64::max);
    seen.load = most(&whole_card, &|name| !VIDEO.contains(&name));
    seen.decode = most(&whole_card, &|name| DECODE.contains(&name));
    seen.encode = most(&whole_card, &|name| ENCODE.contains(&name));
    seen.video = most(&whole_card, &|name| VIDEO.contains(&name) && !DECODE.contains(&name) && !ENCODE.contains(&name));
    seen.mem_mb = seen.known.then(|| each.values().map(|(_, mem_kb)| *mem_kb).sum::<u64>() as f64 / 1024.0);
    seen.users = each
        .into_iter()
        .map(|(pid, (engines, mem_kb))| User {
            pid,
            name: std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|name| name.trim().to_string()).unwrap_or_default(),
            kind: String::new(),
            load: most(&engines, &|_| true),
            mem_mb: Some(mem_kb as f64 / 1024.0),
        })
        .filter(|user| user.mem_mb.is_some_and(|mb| mb >= 1.0) || user.load.is_some_and(|load| load > 0.05))
        .collect();
    seen.users.sort_by(|a, b| b.mem_mb.unwrap_or(0.0).total_cmp(&a.mem_mb.unwrap_or(0.0)).then(a.pid.cmp(&b.pid)));
    seen
}

const TOOL: &str = "nvidia-smi";
const STALE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(15);

type Shared<T> = Arc<Mutex<T>>;

struct Nvidia {
    cards: Shared<Vec<(u32, Instant, Gpu)>>,
    users: Shared<Vec<(u32, User)>>,
    main: Child,
    apps: Option<Child>,
}

pub struct Reader {
    cards: Vec<Card>,
    wants_nvidia: bool,
    nvidia: Option<Nvidia>,
    tried: Option<Instant>,
    before: Option<(Instant, Clients)>,
    past: HashMap<String, Past>,
}

fn stream(name: &str, args: &[&str], mut each: impl FnMut(&str) + Send + 'static) -> Option<Child> {
    let mut child = Command::new(TOOL)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let out = child.stdout.take()?;
    let spawned = std::thread::Builder::new().name(name.to_string()).spawn(move || {
        for line in BufReader::new(out).lines() {
            match line {
                Ok(line) => each(&line),
                Err(_) => break,
            }
        }
    });
    if spawned.is_err() {
        end(&mut child);
        return None;
    }
    Some(child)
}

fn end(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn start_nvidia() -> Option<Nvidia> {
    let help = Command::new(TOOL).arg("--help-query-gpu").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let fields = nvidia_fields(&String::from_utf8_lossy(&help.stdout));
    let query = format!("--query-gpu={}", fields.join(","));
    let cards: Shared<Vec<(u32, Instant, Gpu)>> = Shared::default();
    let users: Shared<Vec<(u32, User)>> = Shared::default();
    let held = cards.clone();
    let main = stream("activity-gpu", &[&query, "--format=csv,noheader,nounits", "-l", "1"], move |line| {
        if let Some((index, gpu)) = nvidia_gpu(&fields, line)
            && let Ok(mut held) = held.lock()
        {
            held.retain(|(at, _, _)| *at != index);
            held.push((index, Instant::now(), gpu));
        }
    })?;
    let shared = users.clone();
    let mut columns: Vec<String> = Vec::new();
    let mut round: (String, Vec<(u32, User)>) = (String::new(), Vec::new());
    let apps = stream("activity-gpu-apps", &["pmon", "-s", "um", "-d", "1", "-o", "T"], move |line| {
        if line.starts_with('#') {
            if let Some(found) = pmon_columns(line) {
                columns = found;
            }
            return;
        }
        let Some((time, row)) = pmon_row(&columns, line) else {
            return;
        };
        if time != round.0 {
            if !round.0.is_empty()
                && let Ok(mut shared) = shared.lock()
            {
                *shared = std::mem::take(&mut round.1);
            }
            round = (time, Vec::new());
        }
        round.1.extend(row);
    });
    Some(Nvidia { cards, users, main, apps })
}

impl Reader {
    pub fn start() -> Reader {
        Reader::at(Path::new("/sys/class/drm"), &pci_ids())
    }

    pub fn at(root: &Path, ids: &str) -> Reader {
        let cards = cards_in(root, ids);
        let wants_nvidia = cards.iter().any(|card| card.driver == "nvidia") || Path::new("/proc/driver/nvidia").exists();
        Reader { cards, wants_nvidia, nvidia: None, tried: None, before: None, past: HashMap::new() }
    }

    fn keep_nvidia(&mut self) {
        if !self.wants_nvidia {
            return;
        }
        let alive = self.nvidia.as_mut().is_some_and(|nvidia| matches!(nvidia.main.try_wait(), Ok(None)));
        if alive || self.tried.is_some_and(|at| at.elapsed() < RETRY) {
            return;
        }
        let mut mine = self.cards.iter().filter(|card| card.driver == "nvidia").peekable();
        if mine.peek().is_some() && mine.all(asleep) {
            return;
        }
        self.tried = Some(Instant::now());
        if let Some(mut old) = self.nvidia.take() {
            end(&mut old.main);
            if let Some(apps) = old.apps.as_mut() {
                end(apps);
            }
        }
        self.nvidia = start_nvidia();
    }

    pub fn read(&mut self) -> Vec<Gpu> {
        self.keep_nvidia();
        let mut live: Vec<(u32, Gpu)> = Vec::new();
        if let Some(nvidia) = self.nvidia.as_ref() {
            let users = nvidia.users.lock().map(|users| users.clone()).unwrap_or_default();
            if let Ok(cards) = nvidia.cards.lock() {
                for (index, _, gpu) in cards.iter().filter(|(_, at, _)| at.elapsed() < STALE) {
                    let mut gpu = gpu.clone();
                    gpu.users = users.iter().filter(|(card, _)| card == index).map(|(_, user)| user.clone()).collect();
                    live.push((*index, gpu));
                }
            }
            live.sort_by_key(|(index, _)| *index);
        }
        let scan = self.cards.iter().any(|card| !live.iter().any(|(_, gpu)| gpu.slot == card.slot));
        let now = scan.then(|| (Instant::now(), read_clients()));
        let none = Clients::new();
        let mut out = Vec::new();
        for card in &self.cards {
            if let Some(at) = live.iter().position(|(_, gpu)| gpu.slot == card.slot) {
                let (_, mut gpu) = live.remove(at);
                card_facts(&mut gpu, card);
                out.push(gpu);
                continue;
            }
            let seen = now.as_ref().map(|(when, clients)| {
                let (then, before) = self.before.as_ref().map_or((*when, &none), |(then, before)| (*then, before));
                usage(card, before, clients, when.duration_since(then).as_secs_f64())
            });
            out.push(sysfs_gpu(card, seen.as_ref(), self.past.entry(card.slot.clone()).or_default(), Instant::now()));
        }
        out.extend(live.into_iter().map(|(_, gpu)| gpu));
        self.before = now;
        out
    }
}
