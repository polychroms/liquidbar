use std::cell::RefCell;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gdk::prelude::GdkContextExt;
use gdk_pixbuf::{InterpType, Pixbuf};
use gio::prelude::*;
use gtk::prelude::*;
use serde::Deserialize;

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn config_dir() -> PathBuf {
    home_dir().join(".config/liquidbar")
}

pub fn css_path() -> PathBuf {
    config_dir().join("style.css")
}

pub fn cosmic_favs_path() -> PathBuf {
    home_dir().join(".config/cosmic/com.system76.CosmicAppList/v1/favorites")
}

pub fn sock_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    dir.join("liquidbar.sock")
}

pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct LocalTime {
    pub hour: String,
    pub min: String,
    pub hhmm: String,
    pub full_date: String,
}

pub fn local_time_parts() -> LocalTime {
    let ts = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&ts, &mut tm);
    }
    let fmt = |pattern: &str| -> String {
        let mut buf = [0u8; 64];
        let pat = std::ffi::CString::new(pattern).unwrap();
        let n = unsafe {
            libc::strftime(
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                pat.as_ptr(),
                &tm,
            )
        };
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };
    let hour = fmt("%H");
    let min = fmt("%M");
    let hhmm = format!("{hour}:{min}");
    let full_date = fmt("%A, %d %B");
    LocalTime {
        hour,
        min,
        hhmm,
        full_date,
    }
}

pub fn strip_markup(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .trim()
        .to_string()
}

pub fn truncate(text: &str, limit: usize) -> String {
    let cleaned = text.trim().replace('\n', " ");
    let count = cleaned.chars().count();
    if count <= limit || limit == 0 {
        return cleaned;
    }
    let mut s: String = cleaned.chars().take(limit.saturating_sub(1)).collect();
    while s.ends_with(char::is_whitespace) {
        s.pop();
    }
    s.push('…');
    s
}

pub fn relative_time(ts: f64, now: f64) -> String {
    let diff = (now - ts).max(0.0) as u64;
    if diff < 45 {
        "now".into()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86400)
    }
}

pub fn parse_ron_string_list(text: &str) -> Vec<String> {
    let mut res = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut cur = String::new();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    if let Some(esc) = chars.next() {
                        cur.push(esc);
                    }
                } else if ch == '"' {
                    break;
                } else {
                    cur.push(ch);
                }
            }
            res.push(cur);
        }
    }
    res
}

pub fn normalize_app_key(app_id: &str) -> String {
    let s = app_id.trim().to_ascii_lowercase();
    s.strip_suffix(".desktop").unwrap_or(&s).to_string()
}

pub fn parse_wpctl_vol(out: &str) -> (i32, bool) {
    let muted = out.contains("[MUTED]");
    let pct = out
        .split("Volume:")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|num| num.parse::<f64>().ok())
        .map(|v| (v * 100.0).round() as i32)
        .unwrap_or(0)
        .clamp(0, 150);
    (pct, muted)
}

pub fn decode_file_url(url: &str) -> Option<String> {
    let raw = url.strip_prefix("file://")?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

pub fn run_cmd(prog: &str, args: &[&str]) -> String {
    Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn spawn_detached(prog: &str, args: &[&str]) {
    let _ = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

pub fn send_ipc(cmd: &str) -> Option<String> {
    let path = sock_path();
    let mut stream = UnixStream::connect(&path).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    stream.write_all(cmd.as_bytes()).ok()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut buf = String::new();
    let _ = stream.read_to_string(&mut buf);
    Some(buf.trim().to_string())
}

#[derive(Clone, Debug)]
pub struct SinkInfo {
    pub name: String,
    pub desc: String,
}

#[derive(Clone, Debug)]
pub struct AudioSnapshot {
    pub vol_pct: i32,
    pub vol_muted: bool,
    pub mic_pct: i32,
    pub mic_muted: bool,
    pub sinks: Vec<SinkInfo>,
    pub default_sink: String,
}

#[derive(Deserialize)]
struct PactlSink {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: Option<String>,
}

pub fn query_audio() -> AudioSnapshot {
    let (vol_pct, vol_muted) =
        parse_wpctl_vol(&run_cmd("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]));
    let (mic_pct, mic_muted) = parse_wpctl_vol(&run_cmd(
        "wpctl",
        &["get-volume", "@DEFAULT_AUDIO_SOURCE@"],
    ));
    let default_sink = run_cmd("pactl", &["get-default-sink"]);
    let raw = run_cmd("pactl", &["-f", "json", "list", "sinks"]);
    let sinks = serde_json::from_str::<Vec<PactlSink>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let desc = s
                .description
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| s.name.clone());
            SinkInfo { name: s.name, desc }
        })
        .collect();
    AudioSnapshot {
        vol_pct,
        vol_muted,
        mic_pct,
        mic_muted,
        sinks,
        default_sink,
    }
}

#[derive(Clone, Debug)]
pub struct NetBtPowerSnapshot {
    pub wifi_on: bool,
    pub wifi_ssid: String,
    pub bt_on: bool,
    pub bt_device: String,
    pub power_profile: String,
}

pub fn query_net_bt_power() -> NetBtPowerSnapshot {
    let wifi_on = run_cmd("nmcli", &["-t", "-f", "WIFI", "g"]) == "enabled";
    let mut wifi_ssid = String::new();
    if wifi_on {
        for line in run_cmd("nmcli", &["-t", "-f", "TYPE,STATE,CONNECTION", "dev"]).lines() {
            let mut it = line.splitn(3, ':');
            if let (Some("wifi"), Some("connected"), Some(conn)) = (it.next(), it.next(), it.next())
            {
                wifi_ssid = conn.to_string();
                break;
            }
        }
    }
    let bt_on = run_cmd("bluetoothctl", &["show"]).contains("Powered: yes");
    let mut bt_device = String::new();
    if bt_on {
        if let Some(first) = run_cmd("bluetoothctl", &["devices", "Connected"])
            .lines()
            .next()
        {
            let mut it = first.splitn(3, ' ');
            if let (Some(_), Some(_), Some(name)) = (it.next(), it.next(), it.next()) {
                bt_device = name.to_string();
            }
        }
    }
    let prof = run_cmd("powerprofilesctl", &["get"]);
    let power_profile = if prof.is_empty() {
        "balanced".into()
    } else {
        prof
    };
    NetBtPowerSnapshot {
        wifi_on,
        wifi_ssid,
        bt_on,
        bt_device,
        power_profile,
    }
}

pub fn query_battery() -> Option<(i32, String)> {
    let dir = Path::new("/sys/class/power_supply/BAT0");
    if !dir.exists() {
        return None;
    }
    let pct = fs::read_to_string(dir.join("capacity"))
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()?;
    let status = fs::read_to_string(dir.join("status"))
        .ok()?
        .trim()
        .to_string();
    Some((pct, status))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub player: String,
    pub status: String,
    pub title: String,
    pub artist: String,
    pub art: String,
}

impl MediaInfo {
    pub fn has_media(&self) -> bool {
        !self.title.is_empty() || !self.player.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct NotificationItem {
    pub id: u64,
    pub replaces_id: u32,
    pub app: String,
    pub summary: String,
    pub body: String,
    pub urgency: u8,
    pub ts: f64,
}

pub struct AppRegistry {
    by_id: HashMap<String, gio::AppInfo>,
    by_wm: HashMap<String, gio::AppInfo>,
    by_exec: HashMap<String, gio::AppInfo>,
    pixbuf_cache: HashMap<String, Pixbuf>,
}

impl AppRegistry {
    pub fn new() -> Self {
        let mut r = Self {
            by_id: HashMap::new(),
            by_wm: HashMap::new(),
            by_exec: HashMap::new(),
            pixbuf_cache: HashMap::new(),
        };
        r.reload();
        r
    }

    pub fn reload(&mut self) {
        self.by_id.clear();
        self.by_wm.clear();
        self.by_exec.clear();
        self.pixbuf_cache.clear();
        for app in gio::AppInfo::all() {
            if let Some(id) = app.id() {
                let key = normalize_app_key(id.as_str());
                if !key.is_empty() {
                    self.by_id.insert(key.clone(), app.clone());
                    if let Some((_, tail)) = key.rsplit_once('.') {
                        self.by_id
                            .entry(tail.to_string())
                            .or_insert_with(|| app.clone());
                    }
                }
            }
            if let Some(dapp) = app.downcast_ref::<gio::DesktopAppInfo>() {
                if let Some(swm) = dapp.string("StartupWMClass") {
                    let k = normalize_app_key(swm.as_str());
                    if !k.is_empty() {
                        self.by_wm.insert(k, app.clone());
                    }
                }
                if let Some(exec_line) = dapp.string("Exec") {
                    let trimmed = exec_line.as_str().trim_start();
                    let tok = if let Some(rest) = trimmed.strip_prefix('"') {
                        rest.split('"').next().unwrap_or("")
                    } else {
                        trimmed.split_whitespace().next().unwrap_or("")
                    };
                    if let Some(name) = Path::new(tok).file_name().and_then(|n| n.to_str()) {
                        let key = name.to_ascii_lowercase();
                        // Skip generic launchers so distinct unpinned apps do not merge into one key.
                        if !matches!(
                            key.as_str(),
                            "" | "env"
                                | "sh"
                                | "bash"
                                | "dash"
                                | "zsh"
                                | "python"
                                | "python3"
                                | "flatpak"
                                | "xdg-open"
                                | "gtk-launch"
                                | "wine"
                                | "java"
                        ) {
                            self.by_exec.entry(key).or_insert_with(|| app.clone());
                        }
                    }
                }
            }
        }
    }

    pub fn resolve(&self, app_id: &str) -> Option<gio::AppInfo> {
        let key = normalize_app_key(app_id);
        if key.is_empty() {
            return None;
        }
        for table in [&self.by_id, &self.by_wm, &self.by_exec] {
            if let Some(app) = table.get(&key) {
                return Some(app.clone());
            }
        }
        if let Some((_, short)) = key.rsplit_once('.') {
            for table in [&self.by_id, &self.by_wm, &self.by_exec] {
                if let Some(app) = table.get(short) {
                    return Some(app.clone());
                }
            }
        }
        None
    }

    pub fn canonical_key(&self, app_id: &str) -> String {
        if let Some(app) = self.resolve(app_id) {
            if let Some(id) = app.id() {
                return normalize_app_key(id.as_str());
            }
        }
        normalize_app_key(app_id)
    }

    pub fn load_favorites(&self) -> Vec<String> {
        fs::read_to_string(cosmic_favs_path())
            .map(|s| parse_ron_string_list(&s))
            .unwrap_or_default()
    }

    pub fn make_icon_widget(&mut self, app_id: &str, size: i32) -> gtk::Image {
        let app = self.resolve(app_id);
        let gicon = app.as_ref().and_then(|a| a.icon());
        let cache_key = format!(
            "{}:{size}",
            gicon
                .as_ref()
                .and_then(|g| gio::prelude::IconExt::to_string(g))
                .map(|s| s.to_string())
                .unwrap_or_else(|| app_id.to_string())
        );

        if let Some(pb) = self.pixbuf_cache.get(&cache_key) {
            return gtk::Image::from_pixbuf(Some(pb));
        }
        if let Some(pb) = Self::load_pixbuf(gicon.as_ref(), app_id, size) {
            self.pixbuf_cache.insert(cache_key, pb.clone());
            return gtk::Image::from_pixbuf(Some(&pb));
        }
        if let Some(ref ic) = gicon {
            let img = gtk::Image::from_gicon(ic, gtk::IconSize::LargeToolbar);
            img.set_pixel_size(size);
            return img;
        }
        let img =
            gtk::Image::from_icon_name(Some("application-x-executable"), gtk::IconSize::LargeToolbar);
        img.set_pixel_size(size);
        img
    }

    fn load_pixbuf(gicon: Option<&gio::Icon>, app_id: &str, size: i32) -> Option<Pixbuf> {
        let theme = gtk::IconTheme::default()?;
        let flags = gtk::IconLookupFlags::FORCE_SIZE;
        if let Some(ic) = gicon {
            if let Some(file_ic) = ic.downcast_ref::<gio::FileIcon>() {
                if let Some(path) = file_ic.file().path() {
                    if path.is_file() {
                        if let Ok(pb) = Pixbuf::from_file_at_scale(&path, size, size, true) {
                            return Some(pb);
                        }
                    }
                }
            }
            if let Some(info) = theme.lookup_by_gicon(ic, size, flags) {
                if let Ok(pb) = info.load_icon() {
                    return Some(pb);
                }
            }
        }
        let short = app_id.rsplit('.').next().unwrap_or(app_id).to_ascii_lowercase();
        for name in [
            app_id.to_string(),
            app_id.to_ascii_lowercase(),
            short,
            "application-x-executable".to_string(),
        ] {
            if name.is_empty() {
                continue;
            }
            if Path::new(&name).is_file() {
                if let Ok(pb) = Pixbuf::from_file_at_scale(&name, size, size, true) {
                    return Some(pb);
                }
            }
            if theme.has_icon(&name) {
                if let Ok(Some(pb)) = theme.load_icon(&name, size, flags) {
                    return Some(pb);
                }
            }
        }
        None
    }
}

#[derive(Clone)]
pub struct RoundedArt {
    pub area: gtk::DrawingArea,
    pixbuf: Rc<RefCell<Option<Pixbuf>>>,
    size: i32,
}

impl RoundedArt {
    pub fn new(size: i32, radius: f64) -> Self {
        let area = gtk::DrawingArea::new();
        area.set_size_request(size, size);
        let pixbuf: Rc<RefCell<Option<Pixbuf>>> = Rc::new(RefCell::new(None));
        let pb_ref = pixbuf.clone();
        let sz = size as f64;

        area.connect_draw(move |_, cr| {
            let rounded = |cr: &cairo::Context, w: f64, h: f64, r: f64| {
                cr.new_sub_path();
                cr.arc(w - r, r, r, -PI / 2.0, 0.0);
                cr.arc(w - r, h - r, r, 0.0, PI / 2.0);
                cr.arc(r, h - r, r, PI / 2.0, PI);
                cr.arc(r, r, r, PI, 1.5 * PI);
                cr.close_path();
            };

            rounded(cr, sz, sz, radius);
            cr.clip();
            if let Some(ref pb) = *pb_ref.borrow() {
                cr.set_source_pixbuf(pb, 0.0, 0.0);
                let _ = cr.paint();
            } else {
                let pat = cairo::LinearGradient::new(0.0, 0.0, sz, sz);
                pat.add_color_stop_rgba(0.0, 0.35, 0.65, 1.0, 0.32);
                pat.add_color_stop_rgba(1.0, 0.45, 0.35, 0.95, 0.28);
                let _ = cr.set_source(&pat);
                let _ = cr.paint();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
                cr.select_font_face(
                    "GeistMono Nerd Font",
                    cairo::FontSlant::Normal,
                    cairo::FontWeight::Normal,
                );
                cr.set_font_size(22.0);
                if let Ok(ext) = cr.text_extents("󰎈") {
                    cr.move_to(
                        (sz - ext.width()) / 2.0 - ext.x_bearing(),
                        (sz - ext.height()) / 2.0 - ext.y_bearing(),
                    );
                    let _ = cr.show_text("󰎈");
                }
            }
            cr.reset_clip();
            rounded(cr, sz - 1.0, sz - 1.0, radius);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
            glib::Propagation::Proceed
        });

        Self { area, pixbuf, size }
    }

    pub fn set_art_url(&self, url: &str) {
        let mut loaded = None;
        if let Some(path) = decode_file_url(url) {
            if Path::new(&path).is_file() {
                if let Ok(raw) = Pixbuf::from_file(&path) {
                    let (w, h) = (raw.width(), raw.height());
                    let side = w.min(h).max(1);
                    let cropped = raw.new_subpixbuf((w - side) / 2, (h - side) / 2, side, side);
                    loaded = cropped.scale_simple(self.size, self.size, InterpType::Bilinear);
                }
            }
        }
        *self.pixbuf.borrow_mut() = loaded;
        self.area.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers_work() {
        assert_eq!(strip_markup("<b>Hi</b> &amp; <i>glass</i>"), "Hi & glass");
        assert_eq!(truncate("hello world", 8), "hello w…");
        assert_eq!(truncate("short", 8), "short");
        assert_eq!(relative_time(95.0, 100.0), "now");
        assert_eq!(relative_time(100.0, 225.0), "2m ago");
        assert_eq!(
            parse_ron_string_list("[\n \"firefox\",\n \"discord\",\n]"),
            vec!["firefox", "discord"]
        );
        assert_eq!(normalize_app_key("Firefox.desktop"), "firefox");
        assert_eq!(parse_wpctl_vol("Volume: 0.42"), (42, false));
        assert_eq!(parse_wpctl_vol("Volume: 0.00 [MUTED]"), (0, true));
        assert_eq!(
            decode_file_url("file:///tmp/my%20art.png").as_deref(),
            Some("/tmp/my art.png")
        );
    }
}
