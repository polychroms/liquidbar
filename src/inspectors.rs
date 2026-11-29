use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::sys::{run_cmd, spawn_detached};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CenterView {
    Main,
    Notifications,
    Wifi,
    Bluetooth,
    Battery,
    Audio,
    Display,
}

#[derive(Clone, Debug, Default)]
pub struct WifiNetwork {
    pub in_use: bool,
    pub ssid: String,
    pub signal: i32,
    pub security: String,
    pub rate: String,
    pub freq: String,
}

#[derive(Clone, Debug, Default)]
pub struct WifiDetails {
    pub enabled: bool,
    pub iface: String,
    pub state: String,
    pub ssid: String,
    pub mac: String,
    pub ipv4: String,
    pub gateway: String,
    pub dns: String,
    pub signal: i32,
    pub rate: String,
    pub security: String,
    pub freq: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub tailscale: String,
    pub networks: Vec<WifiNetwork>,
}

#[derive(Clone, Debug, Default)]
pub struct BtDevice {
    pub mac: String,
    pub name: String,
    pub icon: String,
    pub connected: bool,
    pub paired: bool,
    pub battery: Option<i32>,
}

#[derive(Clone, Debug, Default)]
pub struct BluetoothDetails {
    pub powered: bool,
    pub controller_name: String,
    pub controller_mac: String,
    pub discoverable: bool,
    pub devices: Vec<BtDevice>,
}

#[derive(Clone, Debug, Default)]
pub struct ExtraBattery {
    pub name: String,
    pub pct: i32,
    pub status: String,
}

#[derive(Clone, Debug, Default)]
pub struct BatteryDetails {
    pub present: bool,
    pub capacity: i32,
    pub status: String,
    pub ac_online: bool,
    pub usbc_online: bool,
    pub power_w: f64,
    pub voltage_v: f64,
    pub current_a: f64,
    pub energy_now_wh: f64,
    pub energy_full_wh: f64,
    pub energy_design_wh: f64,
    pub health_pct: i32,
    pub cycle_count: Option<i32>,
    pub time_str: String,
    pub technology: String,
    pub model: String,
    pub manufacturer: String,
    pub profile: String,
    pub extras: Vec<ExtraBattery>,
}

#[derive(Clone, Debug, Default)]
pub struct AudioDevice {
    pub name: String,
    pub desc: String,
    pub active_port: String,
    pub spec: String,
    pub muted: bool,
    pub vol_pct: i32,
    pub is_default: bool,
}

#[derive(Clone, Debug, Default)]
pub struct AudioStream {
    pub index: u32,
    pub app_name: String,
    pub media_name: String,
    pub muted: bool,
    pub vol_pct: i32,
}

#[derive(Clone, Debug, Default)]
pub struct AudioDetails {
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
    pub streams: Vec<AudioStream>,
}

#[derive(Clone, Debug, Default)]
pub struct DisplayInfo {
    pub output: String,
    pub make: String,
    pub model: String,
    pub physical: String,
    pub scale: String,
    pub current_mode: String,
    pub adaptive_sync: String,
}

#[derive(Clone, Debug, Default)]
pub struct DisplayDetails {
    pub displays: Vec<DisplayInfo>,
    pub backlight_name: String,
    pub backlight_cur: i64,
    pub backlight_max: i64,
}

pub fn format_bytes(b: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let bf = b as f64;
    if bf >= GB {
        format!("{:.2} GiB", bf / GB)
    } else if bf >= MB {
        format!("{:.1} MiB", bf / MB)
    } else if bf >= KB {
        format!("{:.0} KiB", bf / KB)
    } else {
        format!("{b} B")
    }
}

pub fn format_rate(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1024.0 * 1024.0 {
        format!("{:.1} MB/s", bytes_per_sec / (1024.0 * 1024.0))
    } else if bytes_per_sec >= 1024.0 {
        format!("{:.0} KB/s", bytes_per_sec / 1024.0)
    } else {
        format!("{:.0} B/s", bytes_per_sec)
    }
}

fn read_net_bytes(iface: &str) -> (u64, u64) {
    let Ok(text) = fs::read_to_string("/proc/net/dev") else {
        return (0, 0);
    };
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        if name.trim() == iface {
            let cols: Vec<&str> = rest.split_whitespace().collect();
            if cols.len() >= 9 {
                let rx = cols[0].parse::<u64>().unwrap_or(0);
                let tx = cols[8].parse::<u64>().unwrap_or(0);
                return (rx, tx);
            }
        }
    }
    (0, 0)
}

fn split_nmcli_escaped(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(nxt) = chars.next() {
                cur.push(nxt);
            }
        } else if c == ':' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

pub fn query_wifi_details(rescan: bool) -> WifiDetails {
    if rescan {
        let _ = run_cmd("nmcli", &["dev", "wifi", "rescan"]);
    }
    let enabled = run_cmd("nmcli", &["-t", "-f", "WIFI", "g"]) == "enabled";
    let mut iface = String::new();
    let mut state = String::from("disconnected");
    let mut ssid = String::new();
    let mut tailscale = String::new();

    for line in run_cmd("nmcli", &["-t", "-f", "DEVICE,TYPE,STATE,CONNECTION", "dev"]).lines() {
        let cols = split_nmcli_escaped(line);
        if cols.len() >= 4 {
            if cols[1] == "wifi" && iface.is_empty() {
                iface = cols[0].clone();
                state = cols[2].clone();
                if cols[2] == "connected" {
                    ssid = cols[3].clone();
                }
            } else if cols[0] == "tailscale0" {
                tailscale = cols[2].clone();
            }
        }
    }
    if iface.is_empty() {
        iface = "wlan0".into();
    }

    let mut mac = String::new();
    let mut ipv4 = String::new();
    let mut gateway = String::new();
    let mut dns = String::new();
    for line in run_cmd(
        "nmcli",
        &[
            "-t",
            "-f",
            "GENERAL.HWADDR,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS",
            "dev",
            "show",
            &iface,
        ],
    )
    .lines()
    {
        if let Some((k, v)) = line.split_once(':') {
            let val = v.replace("\\:", ":").trim().to_string();
            if val.is_empty() {
                continue;
            }
            if k == "GENERAL.HWADDR" {
                mac = val;
            } else if k.starts_with("IP4.ADDRESS") && ipv4.is_empty() {
                ipv4 = val;
            } else if k == "IP4.GATEWAY" {
                gateway = val;
            } else if k.starts_with("IP4.DNS") && dns.is_empty() {
                dns = val;
            }
        }
    }

    let mut networks = Vec::new();
    let mut signal = 0;
    let mut rate = String::new();
    let mut security = String::new();
    let mut freq = String::new();

    if enabled {
        let raw_list = run_cmd(
            "nmcli",
            &[
                "-t",
                "-f",
                "IN-USE,SSID,SIGNAL,SECURITY,RATE,FREQ",
                "dev",
                "wifi",
                "list",
                "--rescan",
                "no",
            ],
        );
        let mut seen_ssids = std::collections::HashSet::new();
        for line in raw_list.lines() {
            let cols = split_nmcli_escaped(line);
            if cols.len() >= 6 {
                let in_use = cols[0].trim() == "*";
                let net_ssid = cols[1].trim().to_string();
                if net_ssid.is_empty() {
                    continue;
                }
                let sig = cols[2].trim().parse::<i32>().unwrap_or(0);
                let sec = if cols[3].trim().is_empty() {
                    "Open".into()
                } else {
                    cols[3].trim().to_string()
                };
                let rt = cols[4].trim().to_string();
                let fq = cols[5].trim().to_string();
                if in_use {
                    if ssid.is_empty() {
                        ssid = net_ssid.clone();
                    }
                    signal = sig;
                    security = sec.clone();
                    rate = rt.clone();
                    freq = fq.clone();
                }
                if seen_ssids.insert(net_ssid.clone()) {
                    networks.push(WifiNetwork {
                        in_use,
                        ssid: net_ssid,
                        signal: sig,
                        security: sec,
                        rate: rt,
                        freq: fq,
                    });
                }
            }
        }
        networks.sort_by(|a, b| b.in_use.cmp(&a.in_use).then(b.signal.cmp(&a.signal)));
    }

    let (rx_bytes, tx_bytes) = read_net_bytes(&iface);

    WifiDetails {
        enabled,
        iface,
        state,
        ssid,
        mac,
        ipv4,
        gateway,
        dns,
        signal,
        rate,
        security,
        freq,
        rx_bytes,
        tx_bytes,
        tailscale,
        networks,
    }
}

pub fn query_bluetooth_details(scan: bool) -> BluetoothDetails {
    if scan {
        spawn_detached("bluetoothctl", &["--timeout", "6", "scan", "on"]);
    }
    let show = run_cmd("bluetoothctl", &["show"]);
    let mut powered = false;
    let mut controller_name = String::new();
    let mut controller_mac = String::new();
    let mut discoverable = false;

    for line in show.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Controller ") {
            controller_mac = rest.split_whitespace().next().unwrap_or("").to_string();
        } else if let Some(v) = t.strip_prefix("Name:") {
            controller_name = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Powered:") {
            powered = v.trim() == "yes";
        } else if let Some(v) = t.strip_prefix("Discoverable:") {
            discoverable = v.trim() == "yes";
        }
    }

    let mut devices = Vec::new();
    if powered {
        let mut macs = Vec::new();
        for line in run_cmd("bluetoothctl", &["devices"]).lines() {
            let mut it = line.splitn(3, ' ');
            if let (Some("Device"), Some(mac), Some(_name)) = (it.next(), it.next(), it.next()) {
                macs.push(mac.to_string());
            }
        }
        for mac in macs {
            let info = run_cmd("bluetoothctl", &["info", &mac]);
            let mut name = mac.clone();
            let mut icon = String::new();
            let mut connected = false;
            let mut paired = false;
            let mut battery = None;
            for line in info.lines() {
                let t = line.trim();
                if let Some(v) = t.strip_prefix("Name:") {
                    name = v.trim().to_string();
                } else if let Some(v) = t.strip_prefix("Icon:") {
                    icon = v.trim().to_string();
                } else if let Some(v) = t.strip_prefix("Connected:") {
                    connected = v.trim() == "yes";
                } else if let Some(v) = t.strip_prefix("Paired:") {
                    paired = v.trim() == "yes";
                } else if let Some(v) = t.strip_prefix("Battery Percentage:") {
                    if let (Some(l), Some(r)) = (v.find('('), v.find(')')) {
                        if let Ok(pct) = v[l + 1..r].trim().parse::<i32>() {
                            battery = Some(pct);
                        }
                    }
                }
            }
            if paired || connected {
                devices.push(BtDevice {
                    mac,
                    name,
                    icon,
                    connected,
                    paired,
                    battery,
                });
            }
        }
        devices.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.cmp(&b.name)));
    }

    BluetoothDetails {
        powered,
        controller_name,
        controller_mac,
        discoverable,
        devices,
    }
}

fn read_sys_str(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_sys_i64(path: &Path) -> Option<i64> {
    read_sys_str(path)?.parse::<i64>().ok()
}

pub fn query_battery_details() -> BatteryDetails {
    let base = Path::new("/sys/class/power_supply");
    let bat = base.join("BAT0");
    if !bat.exists() {
        return BatteryDetails::default();
    }

    let capacity = read_sys_i64(&bat.join("capacity")).unwrap_or(0) as i32;
    let status = read_sys_str(&bat.join("status")).unwrap_or_else(|| "Unknown".into());
    let energy_now_uwh = read_sys_i64(&bat.join("energy_now")).unwrap_or(0) as f64;
    let energy_full_uwh = read_sys_i64(&bat.join("energy_full")).unwrap_or(0) as f64;
    let energy_design_uwh = read_sys_i64(&bat.join("energy_full_design")).unwrap_or(0) as f64;
    let power_uw = read_sys_i64(&bat.join("power_now")).unwrap_or(0).abs() as f64;
    let voltage_uv = read_sys_i64(&bat.join("voltage_now")).unwrap_or(0).abs() as f64;
    let current_ua = read_sys_i64(&bat.join("current_now")).unwrap_or(0).abs() as f64;
    let cycle_count = read_sys_i64(&bat.join("cycle_count")).map(|v| v as i32);

    let energy_now_wh = energy_now_uwh / 1_000_000.0;
    let energy_full_wh = energy_full_uwh / 1_000_000.0;
    let energy_design_wh = energy_design_uwh / 1_000_000.0;
    let power_w = power_uw / 1_000_000.0;
    let voltage_v = voltage_uv / 1_000_000.0;
    let current_a = if current_ua > 0.0 {
        current_ua / 1_000_000.0
    } else if voltage_v > 0.1 {
        power_w / voltage_v
    } else {
        0.0
    };

    let health_pct = if energy_design_wh > 0.1 {
        ((energy_full_wh / energy_design_wh) * 100.0).round() as i32
    } else {
        100
    };

    let time_str = if power_w > 0.3 {
        let hours = if status == "Charging" {
            (energy_full_wh - energy_now_wh).max(0.0) / power_w
        } else if status == "Discharging" {
            energy_now_wh / power_w
        } else {
            0.0
        };
        if hours > 0.01 && hours < 48.0 {
            let mins = (hours * 60.0).round() as i32;
            let h = mins / 60;
            let m = mins % 60;
            let suffix = if status == "Charging" { "to full" } else { "left" };
            if h > 0 {
                format!("{h}h {m:02}m {suffix}")
            } else {
                format!("{m}m {suffix}")
            }
        } else {
            status.clone()
        }
    } else if status == "Full" {
        "Fully charged".into()
    } else {
        status.clone()
    };

    let ac_online = read_sys_i64(&base.join("AC0/online")).unwrap_or(0) == 1;
    let mut usbc_online = false;
    let mut extras = Vec::new();
    if let Ok(entries) = fs::read_dir(base) {
        for ent in entries.flatten() {
            let fname = ent.file_name().to_string_lossy().to_string();
            if fname == "BAT0" || fname == "AC0" {
                continue;
            }
            let p = ent.path();
            let typ = read_sys_str(&p.join("type")).unwrap_or_default();
            if typ == "USB" {
                if read_sys_i64(&p.join("online")).unwrap_or(0) == 1 {
                    usbc_online = true;
                }
            } else if typ == "Battery" {
                if let Some(pct) = read_sys_i64(&p.join("capacity")) {
                    let model = read_sys_str(&p.join("model_name")).unwrap_or_else(|| fname.clone());
                    let st = read_sys_str(&p.join("status")).unwrap_or_else(|| "Unknown".into());
                    if pct > 0 || st != "Unknown" {
                        extras.push(ExtraBattery {
                            name: model,
                            pct: pct as i32,
                            status: st,
                        });
                    }
                }
            }
        }
    }

    let prof = run_cmd("powerprofilesctl", &["get"]);
    let profile = if prof.is_empty() {
        "balanced".into()
    } else {
        prof
    };

    BatteryDetails {
        present: true,
        capacity,
        status,
        ac_online,
        usbc_online,
        power_w,
        voltage_v,
        current_a,
        energy_now_wh,
        energy_full_wh,
        energy_design_wh,
        health_pct,
        cycle_count,
        time_str,
        technology: read_sys_str(&bat.join("technology")).unwrap_or_else(|| "Li-ion".into()),
        model: read_sys_str(&bat.join("model_name")).unwrap_or_else(|| "Battery".into()),
        manufacturer: read_sys_str(&bat.join("manufacturer")).unwrap_or_default(),
        profile,
        extras,
    }
}

#[derive(Deserialize)]
struct PactlVolChan {
    #[serde(default)]
    value_percent: String,
}

#[derive(Deserialize)]
struct PactlDevJson {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    sample_specification: Option<String>,
    #[serde(default)]
    active_port: Option<String>,
    #[serde(default)]
    mute: bool,
    #[serde(default)]
    volume: std::collections::HashMap<String, PactlVolChan>,
}

#[derive(Deserialize)]
struct PactlStreamJson {
    #[serde(default)]
    index: u32,
    #[serde(default)]
    mute: bool,
    #[serde(default)]
    volume: std::collections::HashMap<String, PactlVolChan>,
    #[serde(default)]
    properties: std::collections::HashMap<String, String>,
}

fn parse_pactl_vol_map(vol: &std::collections::HashMap<String, PactlVolChan>) -> i32 {
    for ch in vol.values() {
        let s = ch.value_percent.trim().trim_end_matches('%');
        if let Ok(v) = s.parse::<i32>() {
            return v.clamp(0, 150);
        }
    }
    0
}

pub fn query_audio_details() -> AudioDetails {
    let def_sink = run_cmd("pactl", &["get-default-sink"]);
    let def_src = run_cmd("pactl", &["get-default-source"]);

    let sinks = serde_json::from_str::<Vec<PactlDevJson>>(&run_cmd(
        "pactl",
        &["-f", "json", "list", "sinks"],
    ))
    .unwrap_or_default()
    .into_iter()
    .map(|d| AudioDevice {
        is_default: d.name == def_sink,
        desc: d.description.unwrap_or_else(|| d.name.clone()),
        name: d.name,
        active_port: d.active_port.unwrap_or_default(),
        spec: d.sample_specification.unwrap_or_default(),
        muted: d.mute,
        vol_pct: parse_pactl_vol_map(&d.volume),
    })
    .collect();

    let sources = serde_json::from_str::<Vec<PactlDevJson>>(&run_cmd(
        "pactl",
        &["-f", "json", "list", "sources"],
    ))
    .unwrap_or_default()
    .into_iter()
    .filter(|d| !d.name.ends_with(".monitor"))
    .map(|d| AudioDevice {
        is_default: d.name == def_src,
        desc: d.description.unwrap_or_else(|| d.name.clone()),
        name: d.name,
        active_port: d.active_port.unwrap_or_default(),
        spec: d.sample_specification.unwrap_or_default(),
        muted: d.mute,
        vol_pct: parse_pactl_vol_map(&d.volume),
    })
    .collect();

    let streams = serde_json::from_str::<Vec<PactlStreamJson>>(&run_cmd(
        "pactl",
        &["-f", "json", "list", "sink-inputs"],
    ))
    .unwrap_or_default()
    .into_iter()
    .map(|s| {
        let app_name = s
            .properties
            .get("application.name")
            .or_else(|| s.properties.get("application.process.binary"))
            .cloned()
            .unwrap_or_else(|| format!("Stream #{}", s.index));
        let media_name = s
            .properties
            .get("media.name")
            .cloned()
            .unwrap_or_default();
        AudioStream {
            index: s.index,
            app_name,
            media_name,
            muted: s.mute,
            vol_pct: parse_pactl_vol_map(&s.volume),
        }
    })
    .collect();

    AudioDetails {
        sinks,
        sources,
        streams,
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ch.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn query_display_details() -> DisplayDetails {
    let raw = strip_ansi(&run_cmd("cosmic-randr", &["list"]));
    let mut displays = Vec::new();
    let mut cur: Option<DisplayInfo> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if !line.starts_with(' ') && !trimmed.is_empty() {
            if let Some(d) = cur.take() {
                displays.push(d);
            }
            let out = trimmed.split_whitespace().next().unwrap_or(trimmed).to_string();
            cur = Some(DisplayInfo {
                output: out,
                ..Default::default()
            });
        } else if let Some(ref mut d) = cur {
            if let Some(v) = trimmed.strip_prefix("Make:") {
                d.make = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("Model:") {
                d.model = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("Physical Size:") {
                d.physical = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("Scale:") {
                d.scale = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("Adaptive Sync:") {
                d.adaptive_sync = v.trim().to_string();
            } else if trimmed.contains("(current)") {
                d.current_mode = trimmed
                    .replace("(current)", "")
                    .replace("(preferred)", "")
                    .trim()
                    .to_string();
            }
        }
    }
    if let Some(d) = cur.take() {
        displays.push(d);
    }

    let mut backlight_name = String::new();
    let mut backlight_cur = 0;
    let mut backlight_max = 0;
    if let Ok(entries) = fs::read_dir("/sys/class/backlight") {
        if let Some(ent) = entries.flatten().next() {
            backlight_name = ent.file_name().to_string_lossy().to_string();
            let p = ent.path();
            backlight_cur = read_sys_i64(&p.join("brightness")).unwrap_or(0);
            backlight_max = read_sys_i64(&p.join("max_brightness")).unwrap_or(0);
        }
    }

    DisplayDetails {
        displays,
        backlight_name,
        backlight_cur,
        backlight_max,
    }
}
