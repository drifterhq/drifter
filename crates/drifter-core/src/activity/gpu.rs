use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{memory_words, percent_words};
use crate::lang::{t, tf};

const MIB: f64 = 1024.0 * 1024.0;

pub const DRIVERS: [(&str, &str); 14] = [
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
];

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
}

impl Gpu {
    pub fn short(&self) -> &str {
        let mut name = self.name.as_str();
        for lead in ["NVIDIA ", "AMD ", "Intel ", "GeForce ", "Radeon "] {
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub dir: PathBuf,
    pub slot: String,
    pub driver: String,
    pub name: String,
    pub ids: Option<(u16, u16)>,
    pub maker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Client {
    pub pid: u32,
    pub driver: String,
    pub slot: String,
    pub engines: HashMap<String, u64>,
    pub mem_kb: u64,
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
                (Some(rpm), _) => format!("{} rpm", whole(rpm)),
                (None, true) => t("Stopped").to_string(),
                (None, false) => String::new(),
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
            users: Vec::new(),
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
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string()).filter(|text| !text.is_empty())
}

fn number(path: &Path) -> Option<f64> {
    text(path)?.parse().ok()
}

fn hex(path: &Path) -> Option<u16> {
    u16::from_str_radix(text(path)?.trim_start_matches("0x"), 16).ok()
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
        return tf("{} graphics", &[&brand]);
    };
    let plain = match (part.rfind('['), part.rfind(']')) {
        (Some(open), Some(close)) if close > open + 1 => &part[open + 1..close],
        _ => part,
    };
    match plain.starts_with(brand) {
        true => plain.to_string(),
        false => format!("{brand} {plain}"),
    }
}

pub fn cards() -> Vec<Card> {
    let ids = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"]
        .iter()
        .find_map(|path| std::fs::read(path).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut found: Vec<(u32, Card)> = Vec::new();
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some(at) = file.strip_prefix("card").and_then(|rest| rest.parse::<u32>().ok()) else {
            continue;
        };
        let dir = entry.path();
        let device = dir.join("device");
        let Some(driver) = std::fs::read_link(device.join("driver")).ok().and_then(|link| link.file_name().map(|name| name.to_string_lossy().into_owned())) else {
            continue;
        };
        let Some((_, brand)) = DRIVERS.iter().find(|(name, _)| *name == driver) else {
            continue;
        };
        let slot = std::fs::canonicalize(&device)
            .ok()
            .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| file.clone());
        let ids_pair = hex(&device.join("vendor")).zip(hex(&device.join("device")));
        let part = ids_pair.and_then(|(vendor, part)| pci_names(&ids, vendor, Some(part)).1);
        let maker = hex(&device.join("subsystem_vendor")).and_then(|vendor| pci_names(&ids, vendor, None).0);
        found.push((at, Card { dir, slot, driver, name: card_name(brand, part.as_deref()), ids: ids_pair, maker }));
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

pub fn sysfs_gpu(card: &Card, seen: Option<&(Option<f64>, Vec<User>)>) -> Gpu {
    let device = card.dir.join("device");
    let monitor = hwmon(&device);
    let mon = |name: &str| monitor.as_ref().and_then(|dir| number(&dir.join(name)));
    let dev = |name: &str| number(&device.join(name));
    let top = |name: &str| number(&card.dir.join(name));
    let tile = |name: &str| number(&device.join("tile0/gt0/freq0").join(name));
    let positive = |value: Option<f64>| value.filter(|value| *value > 0.0);
    let fan_rpm = mon("fan1_input");
    let raw = Raw {
        load: dev("gpu_busy_percent").or_else(|| seen.and_then(|(load, _)| *load)),
        memory: dev("mem_info_vram_used").zip(dev("mem_info_vram_total")).map(|(used, total)| (used / MIB, total / MIB)).filter(|(_, total)| *total > 0.0),
        temp: mon("temp1_input").map(|value| value / 1000.0),
        temp_limit: positive(mon("temp1_crit").map(|value| value / 1000.0)),
        watts: mon("power1_average").or_else(|| mon("power1_input")).map(|value| value / 1e6),
        watts_limit: positive(mon("power1_cap").map(|value| value / 1e6)),
        fan: mon("pwm1").filter(|_| fan_rpm.is_some()).map(|value| value / 255.0 * 100.0),
        fan_rpm,
        clock: mon("freq1_input")
            .map(|value| value / 1e6)
            .or_else(|| positive(top("gt_act_freq_mhz")))
            .or_else(|| top("gt_cur_freq_mhz"))
            .or_else(|| positive(tile("act_freq")))
            .or_else(|| tile("cur_freq")),
        clock_max: text(&device.join("pp_dpm_sclk"))
            .and_then(|table| last_mhz(&table))
            .or_else(|| top("gt_RP0_freq_mhz"))
            .or_else(|| top("gt_max_freq_mhz"))
            .or_else(|| tile("rp0_freq"))
            .or_else(|| tile("max_freq")),
        mem_clock: mon("freq2_input").map(|value| value / 1e6),
        mem_clock_max: text(&device.join("pp_dpm_mclk")).and_then(|table| last_mhz(&table)),
        encode: None,
        decode: None,
    };
    let mut facts: Vec<(String, String)> = Vec::new();
    let mut fact = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            facts.push((t(label).to_string(), value));
        }
    };
    let range = |low: Option<f64>, high: Option<f64>| low.zip(high).map(|(low, high)| tf("{} to {} MHz", &[&whole(low), &whole(high)]));
    fact("Core clock", of_words(raw.clock, raw.clock_max, "MHz"));
    fact("Clock range in use", range(top("gt_min_freq_mhz").or_else(|| tile("min_freq")), top("gt_max_freq_mhz").or_else(|| tile("max_freq"))));
    fact("Hardware clock range", range(top("gt_RPn_freq_mhz").or_else(|| tile("rpn_freq")), top("gt_RP0_freq_mhz").or_else(|| tile("rp0_freq"))));
    fact("Boost clock", top("gt_boost_freq_mhz").map(|value| format!("{} MHz", whole(value))));
    fact("Memory clock", of_words(raw.mem_clock, raw.mem_clock_max, "MHz"));
    fact("Performance level", text(&device.join("power_dpm_force_performance_level")));
    fact("Memory in use", raw.memory.map(|(used, _)| mb_words(used)));
    fact("Memory total", raw.memory.map(|(_, total)| mb_words(total)));
    fact(
        "Shared memory",
        dev("mem_info_gtt_used").zip(dev("mem_info_gtt_total")).map(|(used, total)| tf("{} of {}", &[&mb_words(used / MIB), &mb_words(total / MIB)])),
    );
    fact("Memory controller", dev("mem_busy_percent").map(percent_words));
    fact("Power draw", raw.watts.map(|watts| format!("{} W", watt_words(watts))));
    fact("Power limit", raw.watts_limit.map(|watts| format!("{} W", whole(watts))));
    fact("Temperature", raw.temp.map(|temp| format!("{}°C", whole(temp))));
    fact("Heat limit", raw.temp_limit.map(|limit| format!("{}°C", whole(limit))));
    fact(
        "Fan",
        match (raw.fan, raw.fan_rpm) {
            (Some(fan), Some(rpm)) => Some(format!("{} rpm · {}%", whole(rpm), whole(fan))),
            (None, Some(rpm)) => Some(format!("{} rpm", whole(rpm))),
            (Some(fan), None) => Some(format!("{}%", whole(fan))),
            (None, None) => None,
        },
    );
    fact("Voltage", mon("in0_input").map(|value| format!("{:.3} V", value / 1000.0)));
    let link = |speed: &str, width: &str| {
        let speed = text(&device.join(speed)).filter(|speed| !speed.starts_with("Unknown"))?;
        let lanes = positive(dev(width))?;
        Some(format!("{} x{}", speed.trim_end_matches(" PCIe"), whole(lanes)))
    };
    fact(
        "PCIe link",
        link("current_link_speed", "current_link_width").map(|now| match link("max_link_speed", "max_link_width") {
            Some(most) if most != now => tf("{}, up to {}", &[&now, &most]),
            _ => now,
        }),
    );
    fact("PCI address", Some(card.slot.clone()).filter(|slot| slot.matches(':').count() == 2));
    fact("Device ID", card.ids.map(|(vendor, part)| format!("{vendor:04X}:{part:04X}")));
    fact("Card maker", card.maker.clone());
    fact("Video BIOS", text(&device.join("vbios_version")));
    Gpu {
        slot: card.slot.clone(),
        name: card.name.clone(),
        detail: tf("Driver {}", &[&card.driver]),
        load: raw.load,
        memory: raw.memory,
        gauges: gauges(&raw),
        facts,
        users: seen.map(|(_, users)| users.clone()).unwrap_or_default(),
    }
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
        let value = value.trim();
        match key {
            "drm-driver" => client.driver = value.to_string(),
            "drm-pdev" => client.slot = value.to_lowercase(),
            "drm-client-id" => id = Some(value.to_string()),
            _ => {
                if let Some(engine) = key.strip_prefix("drm-engine-")
                    && !engine.starts_with("capacity-")
                    && let Some(spent) = value.split_whitespace().next().and_then(|spent| spent.parse::<u64>().ok())
                {
                    client.engines.insert(engine.to_string(), spent);
                }
                for (at, lead) in ["drm-resident-", "drm-total-", "drm-memory-"].iter().enumerate() {
                    if key.starts_with(lead) {
                        sizes[at] += size_kb(value).unwrap_or(0);
                    }
                }
            }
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
            let open = std::fs::read_link(file.path()).is_ok_and(|link| link.starts_with("/dev/dri"));
            if !open {
                continue;
            }
            let Some((id, mut client)) = std::fs::read_to_string(entry.path().join("fdinfo").join(file.file_name())).ok().and_then(|text| parse_fdinfo(&text)) else {
                continue;
            };
            client.pid = pid;
            clients.entry((format!("{}|{}", client.driver, client.slot), id)).or_insert(client);
        }
    }
    clients
}

pub fn usage(card: &Card, before: &Clients, now: &Clients, seconds: f64) -> (Option<f64>, Vec<User>) {
    let window = seconds.max(0.05) * 1e9;
    let mut whole_card: HashMap<&str, f64> = HashMap::new();
    let mut each: HashMap<u32, (HashMap<&str, f64>, u64)> = HashMap::new();
    let mut timed = false;
    for (key, client) in now {
        let mine = client.slot == card.slot || (client.slot.is_empty() && client.driver == card.driver);
        if !mine {
            continue;
        }
        let held = each.entry(client.pid).or_default();
        held.1 += client.mem_kb;
        let Some(was) = before.get(key) else {
            continue;
        };
        for (engine, spent) in &client.engines {
            let Some(old) = was.engines.get(engine) else {
                continue;
            };
            timed = true;
            let busy = spent.saturating_sub(*old) as f64 / window * 100.0;
            *whole_card.entry(engine.as_str()).or_default() += busy;
            *held.0.entry(engine.as_str()).or_default() += busy;
        }
    }
    let most = |engines: &HashMap<&str, f64>| engines.values().copied().fold(0.0, f64::max).min(100.0);
    let mut users: Vec<User> = each
        .into_iter()
        .map(|(pid, (engines, mem_kb))| User {
            pid,
            name: std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|name| name.trim().to_string()).unwrap_or_default(),
            kind: String::new(),
            load: timed.then(|| most(&engines)),
            mem_mb: Some(mem_kb as f64 / 1024.0),
        })
        .filter(|user| user.mem_mb.is_some_and(|mb| mb >= 1.0) || user.load.is_some_and(|load| load > 0.05))
        .collect();
    users.sort_by(|a, b| b.mem_mb.unwrap_or(0.0).total_cmp(&a.mem_mb.unwrap_or(0.0)).then(a.pid.cmp(&b.pid)));
    (timed.then(|| most(&whole_card)), users)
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
        let cards = cards();
        let wants_nvidia = cards.iter().any(|card| card.driver == "nvidia") || std::path::Path::new("/proc/driver/nvidia").exists();
        Reader { cards, wants_nvidia, nvidia: None, tried: None, before: None }
    }

    fn keep_nvidia(&mut self) {
        if !self.wants_nvidia {
            return;
        }
        let alive = self.nvidia.as_mut().is_some_and(|nvidia| matches!(nvidia.main.try_wait(), Ok(None)));
        if alive || self.tried.is_some_and(|at| at.elapsed() < RETRY) {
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
            out.push(sysfs_gpu(card, seen.as_ref()));
        }
        out.extend(live.into_iter().map(|(_, gpu)| gpu));
        self.before = now;
        out
    }
}
