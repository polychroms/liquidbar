mod ffi;
mod inspectors;
mod sys;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use gdk::prelude::*;
use gtk::prelude::*;

use crate::ffi::{Edge, KeyboardMode, Layer, WaylandBridge};
use crate::inspectors::{
    format_bytes, format_rate, query_audio_details, query_battery_details, query_bluetooth_details,
    query_display_details, query_wifi_details, AudioDetails, BatteryDetails, BluetoothDetails,
    CenterView, DisplayDetails, WifiDetails,
};
use crate::sys::{
    cosmic_favs_path, css_path, home_dir, local_time_parts, now_secs, query_audio, query_battery,
    query_net_bt_power, relative_time, send_ipc, sock_path, spawn_detached, strip_markup, truncate,
    AppRegistry, AudioSnapshot, MediaInfo, NetBtPowerSnapshot, NotificationItem, RoundedArt,
    SinkInfo,
};

enum AppMsg {
    Audio(AudioSnapshot),
    NetBtPower(NetBtPowerSnapshot),
    Media(MediaInfo),
    Notification {
        app_name: String,
        replaces_id: u32,
        summary: String,
        body: String,
        urgency: u8,
    },
    WifiDetails(WifiDetails),
    BluetoothDetails(BluetoothDetails),
    BatteryDetails(BatteryDetails),
    AudioDetails(AudioDetails),
    DisplayDetails(DisplayDetails),
    ReloadCss,
    ReloadFavorites,
}

#[derive(Clone)]
struct QuickTile {
    shell: gtk::Box,
    icon: GlyphIcon,
    sub: gtk::Label,
}

#[derive(Clone)]
struct DockAppSlot {
    key: String,
    raw_id: String,
    btn: gtk::Button,
    dot: gtk::Box,
    win_indices: Rc<RefCell<Vec<i32>>>,
}

#[derive(Clone)]
struct OverflowAppEntry {
    key: String,
    raw_id: String,
    wins: Vec<ffi::ToplevelInfo>,
}

type DockEntry = (String, String, Vec<ffi::ToplevelInfo>);

struct SlideAnim {
    pos: f64,
    vel: f64,
    active: bool,
    snapshot: Option<cairo::ImageSurface>,
    tick: Option<gtk::TickCallbackId>,
}

impl SlideAnim {
    fn new(pos: f64) -> Self {
        Self {
            pos,
            vel: 0.0,
            active: false,
            snapshot: None,
            tick: None,
        }
    }

    fn stop(&mut self) {
        if let Some(id) = self.tick.take() {
            id.remove();
        }
    }

    fn invalidate_snap(&mut self) {
        if self.active {
            self.snapshot = None;
        }
    }
}

fn stack_right_margin(slot: usize, pill_w: i32) -> i32 {
    5 + (slot as i32) * (pill_w.max(54) + 6)
}

fn overlay_right_margin(visible_docks: usize, pill_w: i32) -> i32 {
    if visible_docks == 0 {
        return 4;
    }
    stack_right_margin(visible_docks, pill_w) + 5
}

fn max_stack_count(mon_w: i32, pill_w: i32) -> usize {
    let step = (pill_w.max(54) + 6).max(60);
    ((mon_w - 40).max(step) / step).max(1) as usize
}

struct DockBar {
    slot: usize,
    bar_win: gtk::Window,
    bar_pill: gtk::Box,
    dock_layout: gtk::Layout,
    launcher_btn: gtk::Button,
    overview_btn: gtk::Button,
    bottom_box: gtk::Box,
    apps_box: gtk::Box,
    dock_apps: Vec<DockAppSlot>,
    overflow_btn: gtk::Button,
    bar_media_btn: gtk::Button,
    bar_media_icon: GlyphIcon,
    bar_vol_btn: gtk::Button,
    bar_vol_icon: GlyphIcon,
    bar_vol_lbl: gtk::Label,
    bar_bri_btn: gtk::Button,
    bar_bri_lbl: gtk::Label,
    dock_wifi_btn: gtk::Button,
    bar_wifi_icon: GlyphIcon,
    dock_bt_btn: gtk::Button,
    bar_bt_icon: GlyphIcon,
    bar_bat_btn: gtk::Button,
    bar_bat_icon: GlyphIcon,
    bar_bat_lbl: gtk::Label,
    clock_btn: gtk::Button,
    bar_hour_lbl: gtk::Label,
    bar_min_lbl: gtk::Label,
    notif_btn: gtk::Button,
    center_btn: gtk::Button,
    bar_bell_icon: GlyphIcon,
    bar_notif_badge: gtk::Label,
    visible: bool,
    hovering: bool,
    anim: SlideAnim,
    x_shown: f64,
    x_hidden: f64,
    size: (i32, i32),
    pill_w: i32,
}

impl DockBar {
    fn wid(&self) -> usize {
        self.bar_win.as_ptr() as usize
    }

    fn sync_input_region(&self) {
        if self.size.0 <= 0 || self.size.1 <= 0 {
            return;
        }
        // Clip input to the visible pill so a bar's 26px slide/shadow gutter never steals clicks from stacked neighbors.
        let rect = cairo::RectangleInt::new(
            self.x_shown as i32,
            0,
            self.pill_w.max(50),
            (self.size.1 - 2).max(200),
        );
        let region = cairo::Region::create_rectangle(&rect);
        self.bar_win.input_shape_combine_region(Some(&region));
    }

    fn sync_geometry(&mut self, dock_apps_cap: &mut usize) -> bool {
        let avail_h = if self.bar_win.is_mapped() && self.bar_win.allocated_height() > 200 {
            self.bar_win.allocated_height()
        } else {
            let mon_h = gdk::Display::default()
                .and_then(|d| {
                    self.bar_win
                        .window()
                        .and_then(|gw| d.monitor_at_window(&gw))
                        .or_else(|| d.primary_monitor())
                        .or_else(|| d.monitor(0))
                })
                .map(|m| m.geometry().height())
                .unwrap_or(900);
            (mon_h - 8).max(320)
        };
        let (pad_l, pad_r, pad_t, pad_b) = (26, 0, 0, 2);
        let pill_h = (avail_h - pad_t - pad_b).max(200);
        self.bar_pill.set_size_request(-1, pill_h);

        let (_, l_nat) = self.launcher_btn.preferred_size();
        let (_, o_nat) = self.overview_btn.preferred_size();
        let (_, bot_nat) = self.bottom_box.preferred_size();
        let reserved = l_nat.height + o_nat.height + bot_nat.height + 52;
        let apps_avail = (pill_h - reserved).max(49);
        let new_cap = (apps_avail / 49).max(2) as usize;
        let cap_changed = new_cap != *dock_apps_cap;
        if cap_changed {
            *dock_apps_cap = new_cap;
        }

        let (_, nat) = self.bar_pill.preferred_size();
        let pill_w = nat.width.max(58);
        let win_w = pad_l + pill_w + pad_r;
        let win_h = pad_t + nat.height.max(pill_h) + pad_b;
        self.pill_w = pill_w;
        self.x_shown = pad_l as f64;
        self.x_hidden = (win_w + 4) as f64;
        ffi::layer_set_margin(
            &self.bar_win,
            Edge::Right,
            stack_right_margin(self.slot, pill_w),
        );

        if (win_w, win_h) != self.size {
            self.size = (win_w, win_h);
            self.dock_layout.set_size_request(win_w, win_h);
            self.dock_layout.set_size(win_w as u32, win_h as u32);
            self.bar_win.resize(win_w, win_h);
            self.anim.invalidate_snap();
            if !self.anim.active {
                self.anim.pos = if self.visible {
                    self.x_shown
                } else {
                    self.x_hidden
                };
            }
        }
        self.sync_input_region();
        cap_changed
    }
}

struct AppState {
    bridge: WaylandBridge,
    apps: AppRegistry,
    favorites: Vec<String>,
    css_provider: gtk::CssProvider,
    tx: glib::Sender<AppMsg>,
    running: Arc<AtomicBool>,

    _css_mon: Option<gio::FileMonitor>,
    _fav_mon: Option<gio::FileMonitor>,
    _dbus_mon: Option<gio::DBusConnection>,
    bri_proxy: Option<gio::DBusProxy>,
    _ipc_listener: Option<UnixListener>,

    // Windows & layouts
    trigger_win: gtk::Window,
    backdrop_win: gtk::Window,
    docks: Vec<DockBar>,
    center_win: gtk::Window,
    center_panel: gtk::Box,
    center_layout: gtk::Layout,
    center_stack: gtk::Stack,
    detail_scroll: gtk::ScrolledWindow,
    detail_box: gtk::Box,
    detail_title_lbl: gtk::Label,
    detail_actions_box: gtk::Box,
    overflow_win: gtk::Window,
    overflow_list_box: gtk::Box,
    overflow_title_lbl: gtk::Label,
    toast_win: gtk::Window,
    toast_card: gtk::Box,

    // Shared dock state & center navigation
    overflow_apps: Vec<OverflowAppEntry>,
    dock_apps_cap: usize,
    back_btn: gtk::Button,

    // Main Control Center widgets
    center_time_lbl: gtk::Label,
    center_date_lbl: gtk::Label,
    pin_btn: gtk::Button,
    power_strip: gtk::Box,
    qs_wifi: QuickTile,
    qs_bt: QuickTile,
    qs_dnd: QuickTile,
    qs_power: QuickTile,
    qs_caffeine: QuickTile,
    vol_mute_btn: gtk::Button,
    vol_mute_icon: GlyphIcon,
    vol_scale: gtk::Scale,
    vol_pct_lbl: gtk::Label,
    sink_expand_icon: GlyphIcon,
    sink_list_box: gtk::Box,
    mic_mute_btn: gtk::Button,
    mic_mute_icon: GlyphIcon,
    mic_scale: gtk::Scale,
    mic_pct_lbl: gtk::Label,
    bri_scale: gtk::Scale,
    bri_pct_lbl: gtk::Label,
    media_card: gtk::Box,
    media_art: RoundedArt,
    media_player_lbl: gtk::Label,
    media_title_lbl: gtk::Label,
    media_artist_lbl: gtk::Label,
    media_play_icon: GlyphIcon,
    notif_title_lbl: gtk::Label,
    notif_scroll: gtk::ScrolledWindow,
    notif_list_box: gtk::Box,

    // Runtime & animation state
    bar_pinned: bool,
    hide_seq: u64,
    center_open: bool,
    overflow_open: bool,
    center_view: CenterView,
    clock_trigger: bool,
    power_menu_open: bool,
    sink_menu_open: bool,
    dnd: bool,
    caffeine_proc: Option<Child>,
    app_cycle_idx: HashMap<String, usize>,

    hide_timer: Option<glib::SourceId>,
    fallback_hide_timer: Option<glib::SourceId>,
    vol_debounce: Option<glib::SourceId>,
    mic_debounce: Option<glib::SourceId>,
    bri_debounce: Option<glib::SourceId>,
    updating_sliders: Rc<Cell<bool>>,

    center_anim: SlideAnim,
    center_x_shown: f64,
    center_x_hidden: f64,
    center_size: (i32, i32),

    // Hardware state
    sinks: Vec<SinkInfo>,
    default_sink: String,
    bri_pct: i32,
    bri_max: i32,
    wifi_on: bool,
    bt_on: bool,
    power_profile: String,
    notif_dnd_btn: Option<gtk::Button>,
    last_btn_anim_ts: f64,
    media: MediaInfo,
    last_audio: Option<AudioSnapshot>,
    last_net: Option<NetBtPowerSnapshot>,
    last_net_sample: Option<(f64, u64, u64)>,

    // Notifications & toasts
    notifications: Vec<NotificationItem>,
    unread_count: usize,
    next_nid: u64,
    toast_items: Vec<NotificationItem>,
    toast_hover: bool,
    toast_timer: Option<glib::SourceId>,

    blur_cache: HashMap<usize, (i32, i32, i32, i32, i32)>,
}

type SharedApp = Rc<RefCell<AppState>>;

fn prep_rgba_window(win: &gtk::Window) {
    if let Some(screen) = gtk::prelude::GtkWindowExt::screen(win) {
        if let Some(visual) = screen.rgba_visual() {
            win.set_visual(Some(&visual));
        }
    }
    win.set_app_paintable(true);
    win.set_decorated(false);
    win.set_resizable(false);
}

fn reveal_widget(w: &gtk::Widget) {
    w.show();
    if let Some(c) = w.downcast_ref::<gtk::Container>() {
        for child in c.children() {
            child.show_all();
        }
    }
}

fn make_divider() -> gtk::Box {
    let d = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    d.style_context().add_class("dock-divider");
    d.set_size_request(-1, 1);
    d
}

#[derive(Clone)]
struct GlyphIcon {
    da: gtk::DrawingArea,
    text: Rc<RefCell<String>>,
}

impl GlyphIcon {
    fn new(glyph: &str, font_desc: &str, min_w: i32, min_h: i32, class: Option<&str>) -> Self {
        let da = gtk::DrawingArea::new();
        da.set_size_request(min_w, min_h);
        if let Some(c) = class {
            da.style_context().add_class(c);
        }
        let text = Rc::new(RefCell::new(glyph.to_string()));
        let text_c = text.clone();
        let desc = pango::FontDescription::from_string(font_desc);
        let has_class = class.is_some();
        da.connect_draw(move |w, cr| {
            // Center Nerd Font ink bounding box instead of narrow monospace logical advance.
            let ctx = if has_class {
                w.style_context()
            } else if let Some(btn) = w.ancestor(gtk::Button::static_type()) {
                btn.style_context()
            } else {
                w.style_context()
            };
            let alloc = w.allocation();
            let txt = text_c.borrow();
            let layout = w.create_pango_layout(Some(txt.as_str()));
            layout.set_font_description(Some(&desc));
            let (ink, _) = layout.pixel_extents();
            let x = (alloc.width() as f64 - ink.width() as f64) * 0.5 - ink.x() as f64;
            let y = (alloc.height() as f64 - ink.height() as f64) * 0.5 - ink.y() as f64;
            gtk::render_layout(&ctx, cr, x, y, &layout);
            glib::Propagation::Proceed
        });
        Self { da, text }
    }

    fn widget(&self) -> &gtk::DrawingArea {
        &self.da
    }

    fn set_text(&self, s: &str) {
        let mut cur = self.text.borrow_mut();
        if *cur != s {
            *cur = s.to_string();
            self.da.queue_draw();
        }
    }
}

fn make_glyph_btn(glyph: &str, font_desc: &str, min_size: i32) -> (gtk::Button, GlyphIcon) {
    let b = gtk::Button::new();
    let ico = GlyphIcon::new(glyph, font_desc, min_size, min_size, None);
    b.add(ico.widget());
    (b, ico)
}

fn make_icon_text_box(
    icon: &str,
    text: &str,
    font_desc: &str,
    centered: bool,
    max_chars: i32,
) -> (gtk::Box, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    if centered {
        row.set_halign(gtk::Align::Center);
    }
    row.pack_start(
        GlyphIcon::new(icon, font_desc, 16, 16, None).widget(),
        false,
        false,
        0,
    );
    let lbl = gtk::Label::new(Some(text));
    lbl.set_xalign(0.0);
    if max_chars > 0 {
        lbl.set_ellipsize(pango::EllipsizeMode::End);
        lbl.set_max_width_chars(max_chars);
    }
    row.pack_start(&lbl, !centered, !centered, 0);
    (row, lbl)
}

fn make_icon_pill_btn(icon: &str, text: &str) -> gtk::Button {
    let b = gtk::Button::new();
    let (row, _) = make_icon_text_box(icon, text, "GeistMono Nerd Font 12", true, 0);
    b.add(&row);
    b
}

fn clear_box(b: &gtk::Box) {
    for c in b.children() {
        b.remove(&c);
    }
}

fn set_class(w: &impl WidgetExt, name: &str, on: bool) {
    let ctx = w.style_context();
    if on {
        ctx.add_class(name);
    } else {
        ctx.remove_class(name);
    }
}

fn capture_widget_snapshot(win: &gtk::Window, widget: &gtk::Widget) -> Option<cairo::ImageSurface> {
    let alloc = widget.allocation();
    if alloc.width() <= 4 || alloc.height() <= 4 {
        return None;
    }
    let scale = win.scale_factor().max(1);
    let surf = cairo::ImageSurface::create(
        cairo::Format::ARgb32,
        alloc.width() * scale,
        alloc.height() * scale,
    )
    .ok()?;
    surf.set_device_scale(scale as f64, scale as f64);
    let cr = cairo::Context::new(&surf).ok()?;
    widget.draw(&cr);
    Some(surf)
}

fn make_kv_row(label: &str, value: &str, val_class: Option<&str>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let l = gtk::Label::new(Some(label));
    l.set_xalign(0.0);
    l.style_context().add_class("kv-label");
    let v = gtk::Label::new(Some(value));
    v.set_xalign(1.0);
    v.set_ellipsize(pango::EllipsizeMode::End);
    v.set_max_width_chars(24);
    v.style_context().add_class(val_class.unwrap_or("kv-val"));
    row.pack_start(&l, false, false, 0);
    row.pack_end(&v, true, true, 0);
    row
}

fn make_qs_tile<F, R>(
    icon: &str,
    title: &str,
    subtitle: &str,
    amber: bool,
    on_left: F,
    on_inspect: Option<R>,
) -> QuickTile
where
    F: Fn() + 'static,
    R: Fn() + Clone + 'static,
{
    let shell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    shell.style_context().add_class("qs-shell");
    if amber {
        shell.style_context().add_class("amber");
    }

    let main_btn = gtk::Button::new();
    main_btn.style_context().add_class("qs-main");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let ico = GlyphIcon::new(icon, "GeistMono Nerd Font 16", 22, 22, Some("qs-icon"));
    let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
    col.set_valign(gtk::Align::Center);
    let t_lbl = gtk::Label::new(Some(title));
    t_lbl.set_xalign(0.0);
    t_lbl.style_context().add_class("qs-title");
    let s_lbl = gtk::Label::new(Some(subtitle));
    s_lbl.set_xalign(0.0);
    s_lbl.style_context().add_class("qs-sub");
    s_lbl.set_ellipsize(pango::EllipsizeMode::End);
    s_lbl.set_max_width_chars(12);

    col.pack_start(&t_lbl, false, false, 0);
    col.pack_start(&s_lbl, false, false, 0);
    row.pack_start(ico.widget(), false, false, 0);
    row.pack_start(&col, true, true, 0);
    main_btn.add(&row);
    main_btn.connect_clicked(move |_| on_left());
    shell.pack_start(&main_btn, true, true, 0);

    if let Some(inspect_cb) = on_inspect {
        let r_cb = inspect_cb.clone();
        main_btn.connect_button_press_event(move |_, ev| {
            if ev.button() == 3 {
                r_cb();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let more_btn = gtk::Button::with_label("›");
        more_btn.style_context().add_class("qs-more");
        more_btn.set_tooltip_text(Some("Show details"));
        more_btn.connect_clicked(move |_| inspect_cb());
        shell.pack_end(&more_btn, false, false, 0);
    }

    QuickTile {
        shell,
        icon: ico,
        sub: s_lbl,
    }
}

impl AppState {
    fn load_css(&self) {
        let path = css_path();
        if path.exists() {
            if let Err(err) = self.css_provider.load_from_path(&path.to_string_lossy()) {
                eprintln!("[liquidbar] CSS load error: {err}");
            } else if let Some(screen) = gdk::Screen::default() {
                gtk::StyleContext::add_provider_for_screen(
                    &screen,
                    &self.css_provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
        }
    }

    fn hide_win(&mut self, win: &gtk::Window) {
        if let Some(gw) = win.window() {
            self.bridge.clear_blur(&gw);
        }
        self.blur_cache.remove(&(win.as_ptr() as usize));
        win.hide();
    }

    fn any_bar_visible(&self) -> bool {
        self.docks.iter().any(|d| d.visible)
    }

    fn visible_dock_count(&self) -> usize {
        self.docks.iter().filter(|d| d.visible).count()
    }

    fn pointer_on_any_bar(&self) -> bool {
        self.docks.iter().any(|d| d.visible && d.hovering)
    }

    fn dock_pill_w(&self) -> i32 {
        self.docks.first().map(|d| d.pill_w).unwrap_or(62).max(54)
    }

    fn invalidate_dock_snaps(&mut self) {
        for dock in &mut self.docks {
            dock.anim.invalidate_snap();
        }
    }

    fn sync_overlay_margins(&self) {
        let vis = self.visible_dock_count();
        let pill_w = self.dock_pill_w();
        let ov_rm = overlay_right_margin(vis.max(1), pill_w);
        ffi::layer_set_margin(&self.center_win, Edge::Right, ov_rm);
        ffi::layer_set_margin(&self.overflow_win, Edge::Right, ov_rm);
        let bot_h = self
            .docks
            .first()
            .map(|d| d.bottom_box.preferred_size().1.height + 16)
            .unwrap_or(260);
        ffi::layer_set_margin(&self.overflow_win, Edge::Bottom, bot_h);
        if self.toast_win.is_visible() {
            ffi::layer_set_margin(
                &self.toast_win,
                Edge::Right,
                overlay_right_margin(vis, pill_w),
            );
        }
    }

    fn trim_extra_docks(&mut self) {
        for extra in self.docks.drain(1..) {
            let mut extra = extra;
            extra.anim.stop();
            let wid = extra.wid();
            if let Some(gw) = extra.bar_win.window() {
                self.bridge.clear_blur(&gw);
            }
            self.blur_cache.remove(&wid);
            extra.bar_win.hide();
            unsafe {
                extra.bar_win.destroy();
            }
        }
    }

    fn cancel_dock_timers(&mut self) {
        if let Some(id) = self.hide_timer.take() {
            id.remove();
        }
        if let Some(id) = self.fallback_hide_timer.take() {
            id.remove();
        }
        for dock in &mut self.docks {
            dock.anim.stop();
        }
    }

    fn sync_dock_geometry(&mut self, _snap: bool) -> bool {
        let mut cap_changed = false;
        let mut cap = self.dock_apps_cap;
        for dock in &mut self.docks {
            cap_changed |= dock.sync_geometry(&mut cap);
        }
        self.dock_apps_cap = cap;
        self.sync_overlay_margins();
        cap_changed
    }

    fn sync_center_geometry(&mut self, _snap: bool) {
        let (_, notif_nat) = self.notif_list_box.preferred_size();
        let target_notif_h = notif_nat.height.clamp(54, 240);
        if self.notif_scroll.min_content_height() != target_notif_h {
            self.notif_scroll.set_min_content_height(target_notif_h);
        }
        let (_, detail_nat) = self.detail_box.preferred_size();
        let target_detail_h = detail_nat.height.clamp(120, 520);
        if self.detail_scroll.min_content_height() != target_detail_h {
            self.detail_scroll.set_min_content_height(target_detail_h);
        }
        let (_, nat) = self.center_panel.preferred_size();
        let (pad_l, pad_r, pad_t, pad_b) = (26, 14, 18, 18);
        let win_w = pad_l + nat.width.max(376) + pad_r;
        let win_h = pad_t + nat.height.max(200) + pad_b;
        self.center_x_shown = pad_l as f64;
        self.center_x_hidden = (win_w + 4) as f64;

        if (win_w, win_h) != self.center_size {
            self.center_size = (win_w, win_h);
            self.center_layout.set_size_request(win_w, win_h);
            self.center_layout.set_size(win_w as u32, win_h as u32);
            self.center_win.resize(win_w, win_h);
            self.center_anim.invalidate_snap();
            if !self.center_anim.active {
                self.center_anim.pos = if self.center_open {
                    self.center_x_shown
                } else {
                    self.center_x_hidden
                };
            }
        }
    }

    fn sync_media_visibility(&self) {
        if self.media.has_media() {
            for dock in &self.docks {
                if dock.visible {
                    reveal_widget(dock.bar_media_btn.upcast_ref());
                }
            }
            if self.center_open {
                reveal_widget(self.media_card.upcast_ref());
            }
        } else {
            for dock in &self.docks {
                dock.bar_media_btn.hide();
            }
            self.media_card.hide();
        }
    }

    fn sync_dock_highlights(&mut self) {
        let active = if self.center_open {
            Some(self.center_view)
        } else {
            None
        };
        let clock_on = active == Some(CenterView::Main) && self.clock_trigger;
        let center_on = active == Some(CenterView::Main) && !self.clock_trigger;
        for dock in &mut self.docks {
            set_class(&dock.dock_wifi_btn, "active", active == Some(CenterView::Wifi));
            set_class(&dock.dock_bt_btn, "active", active == Some(CenterView::Bluetooth));
            set_class(&dock.bar_vol_btn, "active", active == Some(CenterView::Audio));
            set_class(&dock.bar_bri_btn, "active", active == Some(CenterView::Display));
            set_class(&dock.bar_bat_btn, "active", active == Some(CenterView::Battery));
            set_class(&dock.clock_btn, "active", clock_on);
            set_class(
                &dock.notif_btn,
                "active",
                active == Some(CenterView::Notifications),
            );
            set_class(&dock.center_btn, "active", center_on);
            dock.anim.invalidate_snap();
        }
    }

    fn sync_badge(&mut self) {
        let count = self.notifications.len();
        let title = if count > 0 {
            format!("Notifications ({count})")
        } else {
            "Notifications".into()
        };
        self.notif_title_lbl.set_text(&title);
        if self.center_view == CenterView::Notifications {
            self.detail_title_lbl.set_text(&title);
        }
        let unread = self.unread_count;
        let dnd = self.dnd;
        for dock in &mut self.docks {
            dock.bar_bell_icon.set_text(if dnd { "󰂛" } else { "󰂚" });
            set_class(&dock.bar_notif_badge, "dnd", dnd);
            if unread > 0 {
                dock.bar_notif_badge
                    .set_text(&unread.min(99).to_string());
                if dock.visible {
                    dock.bar_notif_badge.show();
                }
            } else {
                dock.bar_notif_badge.hide();
            }
            dock.anim.invalidate_snap();
        }
    }

    fn refresh_clock(&mut self) {
        let lt = local_time_parts();
        for dock in &mut self.docks {
            dock.bar_hour_lbl.set_text(&lt.hour);
            dock.bar_min_lbl.set_text(&lt.min);
            dock.anim.invalidate_snap();
        }
        self.center_time_lbl.set_text(&lt.hhmm);
        self.center_date_lbl.set_text(&lt.full_date);
    }

    fn refresh_battery(&mut self) {
        let Some((pct, status)) = query_battery() else {
            for dock in &self.docks {
                dock.bar_bat_btn.hide();
            }
            return;
        };
        let charging = status == "Charging" || status == "Full";
        let ico = if charging {
            "󰂄"
        } else if pct >= 90 {
            "󰁹"
        } else if pct >= 70 {
            "󰂀"
        } else if pct >= 45 {
            "󰁾"
        } else if pct >= 20 {
            "󰁻"
        } else {
            "󰂃"
        };
        let pct_txt = format!("{pct}%");
        for dock in &mut self.docks {
            dock.bar_bat_icon.set_text(ico);
            dock.bar_bat_lbl.set_text(&pct_txt);
            set_class(&dock.bar_bat_btn, "bat-charging", charging);
            set_class(&dock.bar_bat_btn, "bat-crit", !charging && pct <= 15);
            set_class(
                &dock.bar_bat_btn,
                "bat-low",
                !charging && pct > 15 && pct <= 25,
            );
            dock.anim.invalidate_snap();
        }
    }

    fn apply_bri_pct(&mut self, pct: i32) {
        self.bri_pct = pct;
        let txt = format!("{pct}%");
        for dock in &mut self.docks {
            dock.bar_bri_lbl.set_text(&txt);
            dock.anim.invalidate_snap();
        }
        self.bri_pct_lbl.set_text(&txt);
        self.updating_sliders.set(true);
        self.bri_scale.set_value(pct.max(5) as f64);
        self.updating_sliders.set(false);
    }

    fn apply_bri_raw(&mut self, raw: i32) {
        let pct = ((raw as f64 * 100.0 / self.bri_max.max(1) as f64).round() as i32).clamp(1, 100);
        self.apply_bri_pct(pct);
    }

    fn set_brightness_pct(&self, pct: i32) {
        let clamped = pct.clamp(5, 100);
        let raw = (clamped as f64 * self.bri_max as f64 / 100.0).round() as i32;
        if let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
            let params = (
                "com.system76.CosmicSettingsDaemon",
                "DisplayBrightness",
                raw.to_variant(),
            )
                .to_variant();
            bus.call(
                Some("com.system76.CosmicSettingsDaemon"),
                "/com/system76/CosmicSettingsDaemon",
                "org.freedesktop.DBus.Properties",
                "Set",
                Some(&params),
                None,
                gio::DBusCallFlags::NONE,
                500,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
    }

    fn apply_audio(&mut self, snap: AudioSnapshot) {
        self.last_audio = Some(snap.clone());
        self.sinks = snap.sinks;
        self.default_sink = snap.default_sink;

        let v_ico = if snap.vol_muted || snap.vol_pct == 0 {
            "󰖁"
        } else if snap.vol_pct < 35 {
            "󰕿"
        } else if snap.vol_pct < 70 {
            "󰖀"
        } else {
            "󰕾"
        };
        let vol_txt = if snap.vol_muted {
            "Mute".into()
        } else {
            format!("{}%", snap.vol_pct)
        };
        for dock in &mut self.docks {
            dock.bar_vol_icon.set_text(v_ico);
            dock.bar_vol_lbl.set_text(&vol_txt);
            set_class(&dock.bar_vol_btn, "muted", snap.vol_muted);
            dock.anim.invalidate_snap();
        }

        self.vol_mute_icon.set_text(v_ico);
        set_class(&self.vol_mute_btn, "muted", snap.vol_muted);
        self.vol_pct_lbl.set_text(&format!("{}%", snap.vol_pct));

        let m_ico = if snap.mic_muted { "󰍭" } else { "󰍬" };
        self.mic_mute_icon.set_text(m_ico);
        set_class(&self.mic_mute_btn, "muted", snap.mic_muted);
        self.mic_pct_lbl.set_text(&format!("{}%", snap.mic_pct));

        self.updating_sliders.set(true);
        self.vol_scale.set_value(snap.vol_pct.min(100) as f64);
        self.mic_scale.set_value(snap.mic_pct.min(100) as f64);
        self.updating_sliders.set(false);
    }

    fn apply_net_bt_power(&mut self, snap: NetBtPowerSnapshot) {
        self.last_net = Some(snap.clone());
        self.wifi_on = snap.wifi_on;
        self.bt_on = snap.bt_on;
        self.power_profile = snap.power_profile.clone();

        let wifi_ico = if snap.wifi_on && !snap.wifi_ssid.is_empty() {
            "󰤨"
        } else if snap.wifi_on {
            "󰤯"
        } else {
            "󰤭"
        };
        let bt_ico = if snap.bt_on && !snap.bt_device.is_empty() {
            "󰂱"
        } else if snap.bt_on {
            "󰂯"
        } else {
            "󰂲"
        };
        for dock in &mut self.docks {
            dock.bar_wifi_icon.set_text(wifi_ico);
            dock.bar_bt_icon.set_text(bt_ico);
            dock.anim.invalidate_snap();
        }

        let wifi_sub = if !snap.wifi_ssid.is_empty() {
            snap.wifi_ssid.as_str()
        } else if snap.wifi_on {
            "On"
        } else {
            "Off"
        };
        set_class(&self.qs_wifi.shell, "active", snap.wifi_on);
        self.qs_wifi.sub.set_text(wifi_sub);

        let bt_sub = if !snap.bt_device.is_empty() {
            snap.bt_device.as_str()
        } else if snap.bt_on {
            "On"
        } else {
            "Off"
        };
        set_class(&self.qs_bt.shell, "active", snap.bt_on);
        self.qs_bt.sub.set_text(bt_sub);

        let (p_ico, p_sub, p_act) = match snap.power_profile.as_str() {
            "power-saver" => ("󰌪", "Power Saver", false),
            "performance" => ("󰓅", "Performance", true),
            _ => ("󰾅", "Balanced", true),
        };
        self.qs_power.icon.set_text(p_ico);
        set_class(&self.qs_power.shell, "active", p_act);
        self.qs_power.sub.set_text(p_sub);
    }

    fn apply_media(&mut self, info: MediaInfo) {
        let old_art = self.media.art.clone();
        self.media = info.clone();
        let playing = info.status == "Playing";
        if info.has_media() {
            let title = if !info.title.is_empty() {
                info.title.clone()
            } else {
                info.player.clone()
            };
            let artist = if !info.artist.is_empty() {
                info.artist.clone()
            } else {
                info.status.clone()
            };
            let tip = format!("{title}\n{artist}\nClick: Play/Pause • Right-click: Next");
            let ico = if playing { "󰏤" } else { "󰐊" };
            for dock in &self.docks {
                dock.bar_media_icon.set_text(ico);
                dock.bar_media_btn.set_tooltip_text(Some(&tip));
                set_class(&dock.bar_media_btn, "playing", playing);
            }

            let player_lbl = if info.player.is_empty() {
                "MEDIA".to_string()
            } else {
                info.player.to_ascii_uppercase()
            };
            self.media_player_lbl.set_text(&player_lbl);
            self.media_title_lbl.set_text(&title);
            self.media_artist_lbl.set_text(&artist);
            self.media_play_icon
                .set_text(if playing { "󰏤" } else { "󰐊" });
            if info.art != old_art {
                self.media_art.set_art_url(&info.art);
            }
        }
        self.sync_media_visibility();
        self.sync_dock_geometry(true);
        self.sync_center_geometry(true);
    }

    fn sync_all_docks_state(&mut self) {
        self.refresh_clock();
        self.refresh_battery();
        let bri = self.bri_pct;
        self.apply_bri_pct(bri);
        if let Some(a) = self.last_audio.clone() {
            self.apply_audio(a);
        }
        if let Some(n) = self.last_net.clone() {
            self.apply_net_bt_power(n);
        }
        let m = self.media.clone();
        self.apply_media(m);
        self.sync_badge();
        self.sync_dock_highlights();
    }

    fn hide_toast(&mut self) {
        if let Some(id) = self.toast_timer.take() {
            id.remove();
        }
        self.toast_items.clear();
        let win = self.toast_win.clone();
        self.hide_win(&win);
    }

    fn cleanup(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(mut c) = self.caffeine_proc.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.bridge.cleanup();
        let _ = fs::remove_file(sock_path());
    }
}

fn attach_sliding_blur(
    app: &SharedApp,
    win: &gtk::Window,
    child: &gtk::Widget,
    y_pad: i32,
    radius: i32,
    is_dock: bool,
) {
    let wid = win.as_ptr() as usize;
    let app_draw = app.clone();
    let target = child.clone();

    win.connect_draw(move |w, cr| {
        if !w.is_visible() || !w.is_mapped() {
            return glib::Propagation::Proceed;
        }
        let Some(gw) = w.window() else {
            return glib::Propagation::Proceed;
        };
        let win_alloc = w.allocation();
        let alloc = target.allocation();

        let (anim_active, anim_x) = {
            let mut st = app_draw.borrow_mut();
            let anim_opt = if is_dock {
                st.docks.iter_mut().find(|d| d.wid() == wid).map(|d| &mut d.anim)
            } else {
                Some(&mut st.center_anim)
            };
            let Some(anim) = anim_opt else {
                return glib::Propagation::Proceed;
            };
            if anim.active && anim.snapshot.is_none() && w.is_drawable() {
                anim.snapshot = capture_widget_snapshot(w, &target);
            }
            (anim.active, anim.pos)
        };

        if anim_active {
            let x = anim_x.round() as i32;
            let x0 = x.max(0);
            let x1 = win_alloc.width().min(x + alloc.width());
            let y0 = y_pad.max(0);
            let y1 = win_alloc.height().min(y_pad + alloc.height());
            let vw = x1 - x0;
            let vh = y1 - y0;

            {
                let mut st = app_draw.borrow_mut();
                if vw <= 4 || vh <= 4 {
                    if st.blur_cache.remove(&wid).is_some() {
                        st.bridge.clear_blur(&gw);
                    }
                } else {
                    let rect = (x0, y0, vw, vh, radius);
                    if st.blur_cache.get(&wid) != Some(&rect) {
                        st.blur_cache.insert(wid, rect);
                        st.bridge.set_blur(&gw, x0, y0, vw, vh, radius);
                    }
                }
            }

            let st = app_draw.borrow();
            let snap_opt = if is_dock {
                st.docks
                    .iter()
                    .find(|d| d.wid() == wid)
                    .and_then(|d| d.anim.snapshot.as_ref())
            } else {
                st.center_anim.snapshot.as_ref()
            };
            if let Some(surf) = snap_opt {
                cr.set_operator(cairo::Operator::Clear);
                let _ = cr.paint();
                if vw > 0 && vh > 0 {
                    cr.set_operator(cairo::Operator::Source);
                    cr.rectangle(x0 as f64, y0 as f64, vw as f64, vh as f64);
                    cr.clip();
                    let _ = cr.set_source_surface(surf, anim_x, y_pad as f64);
                    let _ = cr.paint();
                }
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }

        // Live settled mode: normal GTK drawing + exact blur region
        if let Some((x, y)) = target.translate_coordinates(w, 0, 0) {
            if alloc.width() > 4 && alloc.height() > 4 {
                let x0 = x.max(0);
                let x1 = win_alloc.width().min(x + alloc.width());
                let y0 = y.max(0);
                let y1 = win_alloc.height().min(y + alloc.height());
                let vw = x1 - x0;
                let vh = y1 - y0;
                if let Ok(mut st) = app_draw.try_borrow_mut() {
                    if vw <= 4 || vh <= 4 {
                        if st.blur_cache.remove(&wid).is_some() {
                            st.bridge.clear_blur(&gw);
                        }
                    } else {
                        let rect = (x0, y0, vw, vh, radius);
                        if st.blur_cache.get(&wid) != Some(&rect) {
                            st.blur_cache.insert(wid, rect);
                            st.bridge.set_blur(&gw, x0, y0, vw, vh, radius);
                        }
                    }
                }
            }
        }
        glib::Propagation::Proceed
    });

    let app_unmap = app.clone();
    win.connect_unmap(move |w| {
        if let Ok(mut st) = app_unmap.try_borrow_mut() {
            if let Some(gw) = w.window() {
                st.bridge.clear_blur(&gw);
            }
            st.blur_cache.remove(&wid);
            let anim_opt = if is_dock {
                st.docks.iter_mut().find(|d| d.wid() == wid).map(|d| &mut d.anim)
            } else {
                Some(&mut st.center_anim)
            };
            if let Some(anim) = anim_opt {
                anim.snapshot = None;
            }
        }
    });
}

fn attach_toast_blur(app: &SharedApp, win: &gtk::Window, widget: &gtk::Widget, radius: i32) {
    let wid = win.as_ptr() as usize;
    let app_draw = app.clone();
    let target = widget.clone();
    win.connect_draw(move |w, _| {
        if !w.is_visible() || !w.is_mapped() {
            return glib::Propagation::Proceed;
        }
        let (Some(gw), Some((x, y))) = (w.window(), target.translate_coordinates(w, 0, 0)) else {
            return glib::Propagation::Proceed;
        };
        let alloc = target.allocation();
        if alloc.width() > 4 && alloc.height() > 4 {
            let rect = (x, y, alloc.width(), alloc.height(), radius);
            if let Ok(mut st) = app_draw.try_borrow_mut() {
                if st.blur_cache.get(&wid) != Some(&rect) {
                    st.blur_cache.insert(wid, rect);
                    st.bridge.set_blur(&gw, rect.0, rect.1, rect.2, rect.3, radius);
                }
            }
        }
        glib::Propagation::Proceed
    });
    let app_unmap = app.clone();
    win.connect_unmap(move |w| {
        if let Ok(mut st) = app_unmap.try_borrow_mut() {
            if let Some(gw) = w.window() {
                st.bridge.clear_blur(&gw);
            }
            st.blur_cache.remove(&wid);
        }
    });
}

fn run_spring(
    app: &SharedApp,
    target_wid: Option<usize>,
    target_x: f64,
    opening: bool,
    on_done: Option<Box<dyn Fn()>>,
) {
    let win = {
        let mut st = app.borrow_mut();
        let pair = if let Some(wid) = target_wid {
            st.docks
                .iter_mut()
                .find(|d| d.wid() == wid)
                .map(|d| (d.bar_win.clone(), &mut d.anim))
        } else {
            Some((st.center_win.clone(), &mut st.center_anim))
        };
        let Some((win, anim)) = pair else {
            return;
        };
        anim.stop();
        if (anim.pos - target_x).abs() < 0.5 {
            anim.pos = target_x;
            anim.vel = 0.0;
            anim.active = false;
            anim.snapshot = None;
            win.queue_draw();
            drop(st);
            if let Some(cb) = on_done {
                cb();
            }
            return;
        }
        // Snapshot is captured on-demand inside connect_draw after GTK finishes size_allocate
        anim.active = true;
        win
    };

    let stiffness: f64 = if opening { 500.0 } else { 580.0 };
    let damping: f64 = 2.0 * stiffness.sqrt();
    let last_us: Rc<RefCell<Option<i64>>> = Rc::new(RefCell::new(None));
    let done_cb = Rc::new(RefCell::new(on_done));
    let app_c = app.clone();

    let tick_id = win.add_tick_callback(move |w, fc| {
        let now = fc.frame_time();
        let dt_opt = {
            let mut prev = last_us.borrow_mut();
            let d = prev.map(|p| ((now - p) as f64 / 1_000_000.0).clamp(0.001, 0.020));
            *prev = Some(now);
            d
        };

        let finished = {
            let mut st = app_c.borrow_mut();
            let anim_opt = if let Some(wid) = target_wid {
                st.docks
                    .iter_mut()
                    .find(|d| d.wid() == wid)
                    .map(|d| &mut d.anim)
            } else {
                Some(&mut st.center_anim)
            };
            let Some(anim) = anim_opt else {
                return glib::ControlFlow::Break;
            };

            if let Some(dt) = dt_opt {
                let sub_dt = dt * 0.5;
                for _ in 0..2 {
                    let disp = anim.pos - target_x;
                    let acc = -stiffness * disp - damping * anim.vel;
                    anim.vel += acc * sub_dt;
                    anim.pos += anim.vel * sub_dt;
                }
            }

            let done = (anim.pos - target_x).abs() < 0.45 && anim.vel.abs() < 6.0;
            if done {
                anim.pos = target_x;
                anim.vel = 0.0;
                anim.active = false;
                anim.snapshot = None;
                anim.tick = None;
                if let Some(wid) = target_wid {
                    if let Some(d) = st.docks.iter().find(|d| d.wid() == wid) {
                        d.sync_input_region();
                    }
                }
            }
            w.queue_draw();
            done
        };

        if finished {
            if let Some(cb) = done_cb.borrow_mut().take() {
                cb();
            }
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });

    let mut st = app.borrow_mut();
    if let Some(wid) = target_wid {
        if let Some(d) = st.docks.iter_mut().find(|d| d.wid() == wid) {
            d.anim.tick = Some(tick_id);
        }
    } else {
        st.center_anim.tick = Some(tick_id);
    }
}

fn schedule_fallback_hide(app: &SharedApp, delay_ms: u64) {
    let mut st = app.borrow_mut();
    if let Some(id) = st.fallback_hide_timer.take() {
        id.remove();
    }
    if st.bar_pinned || st.center_open || st.overflow_open {
        return;
    }
    let app_c = app.clone();
    let id = glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
        let should_hide = {
            let mut st = app_c.borrow_mut();
            st.fallback_hide_timer = None;
            !st.pointer_on_any_bar() && !st.center_open && !st.overflow_open && !st.bar_pinned
        };
        if should_hide {
            hide_bar(&app_c);
        }
    });
    st.fallback_hide_timer = Some(id);
}

fn show_dock_slot(app: &SharedApp, slot: usize, initial_peek: bool) {
    let created = { slot >= app.borrow().docks.len() };
    if created {
        let dock = build_dock_bar(slot);
        wire_dock_bar(app, &dock);
        {
            let mut st = app.borrow_mut();
            st.docks.push(dock);
            st.sync_all_docks_state();
            st.sync_dock_geometry(false);
        }
        // Populate dock apps before mapping so size and margin settle cleanly on frame 1.
        rebuild_apps_dock(app);
    }

    let (wid, target_x, schedule_fallback, just_revealed_first, need_rebuild) = {
        let mut st = app.borrow_mut();
        st.hide_seq = st.hide_seq.wrapping_add(1);
        if let Some(id) = st.hide_timer.take() {
            id.remove();
        }
        if let Some(id) = st.fallback_hide_timer.take() {
            id.remove();
        }
        st.trigger_win.hide();
        let was_any_visible = st.any_bar_visible();
        let mut cap_changed = false;
        let was_slot_hidden = !st.docks[slot].visible;
        if was_slot_hidden {
            st.refresh_clock();
            st.refresh_battery();
            cap_changed |= st.sync_dock_geometry(false);
            let show_ov = !st.overflow_apps.is_empty();
            {
                let d = &mut st.docks[slot];
                d.visible = true;
                d.anim.stop();
                d.anim.pos = d.x_hidden;
                d.anim.vel = 0.0;
                d.anim.active = true;
                d.anim.snapshot = None;
                d.dock_layout.move_(&d.bar_pill, d.x_shown as i32, 0);
                d.bar_win.show_all();
                d.sync_input_region();
                if show_ov {
                    reveal_widget(d.overflow_btn.upcast_ref());
                } else {
                    d.overflow_btn.hide();
                }
            }
            st.sync_media_visibility();
            st.sync_badge();
            cap_changed |= st.sync_dock_geometry(false);
        } else {
            st.sync_overlay_margins();
        }
        let d = &st.docks[slot];
        (
            d.wid(),
            d.x_shown,
            !st.bar_pinned && !st.center_open && !st.overflow_open,
            !was_any_visible && was_slot_hidden,
            cap_changed,
        )
    };
    if need_rebuild {
        rebuild_apps_dock(app);
    }
    if just_revealed_first {
        refresh_net_bt_power_async(app);
    }

    run_spring(app, Some(wid), target_x, true, None);

    if schedule_fallback {
        schedule_fallback_hide(app, if initial_peek { 2400 } else { 1500 });
    }
}

fn show_bar(app: &SharedApp, initial_peek: bool) {
    let visible_targets: Vec<(usize, f64)> = {
        let mut st = app.borrow_mut();
        st.hide_seq = st.hide_seq.wrapping_add(1);
        if let Some(id) = st.hide_timer.take() {
            id.remove();
        }
        if let Some(id) = st.fallback_hide_timer.take() {
            id.remove();
        }
        st.trigger_win.hide();
        st.sync_overlay_margins();
        st.docks
            .iter()
            .filter(|d| d.visible)
            .map(|d| (d.wid(), d.x_shown))
            .collect()
    };

    if visible_targets.is_empty() {
        show_dock_slot(app, 0, initial_peek);
        return;
    }

    for (wid, tx) in visible_targets {
        run_spring(app, Some(wid), tx, true, None);
    }
    schedule_fallback_hide(app, if initial_peek { 2400 } else { 1500 });
}

fn stack_or_show_bar(app: &SharedApp) {
    let (next_slot, max_slots) = {
        let st = app.borrow();
        let vis = st.visible_dock_count();
        let pill_w = st.dock_pill_w();
        let mon_w = st
            .docks
            .first()
            .and_then(|d| {
                gdk::Display::default().and_then(|disp| {
                    d.bar_win
                        .window()
                        .and_then(|gw| disp.monitor_at_window(&gw))
                        .or_else(|| disp.primary_monitor())
                        .or_else(|| disp.monitor(0))
                })
            })
            .map(|m| m.geometry().width())
            .unwrap_or(1440);
        (vis, max_stack_count(mon_w, pill_w))
    };
    if next_slot < max_slots {
        show_dock_slot(app, next_slot, false);
    } else {
        show_bar(app, false);
    }
}

fn should_open_from_edge(any_visible: bool, any_animating: bool) -> bool {
    !any_visible && !any_animating
}

fn on_edge_event(app: &SharedApp) {
    let should_open = {
        let st = app.borrow();
        should_open_from_edge(st.any_bar_visible(), st.docks.iter().any(|d| d.anim.active))
    };
    if should_open {
        show_bar(app, false);
    }
}

fn hide_bar(app: &SharedApp) {
    let (targets, my_seq) = {
        let mut st = app.borrow_mut();
        if st.center_open || st.overflow_open || st.bar_pinned {
            return;
        }
        st.cancel_dock_timers();
        st.hide_seq = st.hide_seq.wrapping_add(1);
        let my_seq = st.hide_seq;
        let vis: Vec<(usize, f64)> = st
            .docks
            .iter()
            .filter(|d| d.visible)
            .map(|d| (d.wid(), d.x_hidden))
            .collect();
        if vis.is_empty() {
            st.trim_extra_docks();
            if !st.trigger_win.is_visible() {
                st.trigger_win.show_all();
            }
            st.sync_overlay_margins();
            return;
        }
        (vis, my_seq)
    };

    let remaining = Rc::new(Cell::new(targets.len()));
    for (wid, target_x) in targets {
        let app_done = app.clone();
        let rem = remaining.clone();
        run_spring(
            app,
            Some(wid),
            target_x,
            false,
            Some(Box::new(move || {
                let left = rem.get().saturating_sub(1);
                rem.set(left);
                if left > 0 {
                    return;
                }
                let mut st = app_done.borrow_mut();
                if st.hide_seq != my_seq
                    || st.center_open
                    || st.overflow_open
                    || st.bar_pinned
                    || st.pointer_on_any_bar()
                {
                    return;
                }
                let wins: Vec<gtk::Window> = st
                    .docks
                    .iter_mut()
                    .filter(|d| d.visible)
                    .map(|d| {
                        d.visible = false;
                        d.hovering = false;
                        d.bar_win.clone()
                    })
                    .collect();
                for win in wins {
                    st.hide_win(&win);
                }
                st.trim_extra_docks();
                if !st.trigger_win.is_visible() {
                    st.trigger_win.show_all();
                }
                st.sync_overlay_margins();
            })),
        );
    }
}

fn schedule_hide(app: &SharedApp, delay_ms: u64) {
    let mut st = app.borrow_mut();
    if let Some(id) = st.hide_timer.take() {
        id.remove();
    }
    if st.bar_pinned || st.center_open || st.overflow_open {
        return;
    }
    let app_c = app.clone();
    let id = glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
        let should_hide = {
            let mut s = app_c.borrow_mut();
            s.hide_timer = None;
            !s.pointer_on_any_bar() && !s.center_open && !s.overflow_open && !s.bar_pinned
        };
        if should_hide {
            hide_bar(&app_c);
        }
    });
    st.hide_timer = Some(id);
}

fn toggle_bar(app: &SharedApp) {
    let hide = {
        let mut st = app.borrow_mut();
        if st.any_bar_visible() && !st.center_open && !st.overflow_open {
            st.bar_pinned = false;
            set_class(&st.pin_btn, "active", false);
            true
        } else {
            false
        }
    };
    if hide {
        hide_bar(app);
    } else {
        show_bar(app, false);
    }
}

fn toggle_pin(app: &SharedApp) {
    let (pinned, need_hide) = {
        let mut st = app.borrow_mut();
        st.bar_pinned = !st.bar_pinned;
        set_class(&st.pin_btn, "active", st.bar_pinned);
        (st.bar_pinned, !st.pointer_on_any_bar() && !st.center_open)
    };
    if pinned {
        show_bar(app, false);
    } else if need_hide {
        schedule_hide(app, 300);
    }
}

fn switch_center_view(app: &SharedApp, view: CenterView) {
    let (stack, dbox, dtitle, dact, back_btn) = {
        let mut st = app.borrow_mut();
        st.center_view = view;
        if matches!(view, CenterView::Main | CenterView::Notifications) {
            st.unread_count = 0;
            st.sync_badge();
        }
        st.center_anim.invalidate_snap();
        st.sync_dock_highlights();
        (
            st.center_stack.clone(),
            st.detail_box.clone(),
            st.detail_title_lbl.clone(),
            st.detail_actions_box.clone(),
            st.back_btn.clone(),
        )
    };

    if view == CenterView::Main {
        if let Some(child) = stack.child_by_name("main") {
            child.show();
        }
        stack.set_visible_child_name("main");
        app.borrow_mut().sync_center_geometry(false);
        return;
    }

    back_btn.set_visible(view != CenterView::Notifications);
    app.borrow_mut().notif_dnd_btn = None;
    clear_box(&dbox);
    clear_box(&dact);

    if view == CenterView::Notifications {
        dact.show_all();
        if let Some(child) = stack.child_by_name("detail") {
            child.show_all();
        }
        stack.set_visible_child_name("detail");
        render_notifications_details(app);
        return;
    }

    let loading = gtk::Label::new(Some("Loading live details…"));
    loading.style_context().add_class("notif-empty");
    dbox.pack_start(&loading, false, false, 0);

    match view {
        CenterView::Wifi => {
            dtitle.set_text("Wi-Fi & Network");
            let scan_b = make_icon_pill_btn("󰑐", "Scan");
            scan_b.style_context().add_class("pill-btn");
            let a = app.clone();
            scan_b.connect_clicked(move |_| trigger_inspector_refresh(&a, CenterView::Wifi, true));
            dact.pack_start(&scan_b, false, false, 0);

            let (set_b, _) = make_glyph_btn("󰒓", "GeistMono Nerd Font 14", 20);
            set_b.style_context().add_class("icon-circle");
            set_b.set_tooltip_text(Some("Wi-Fi Settings"));
            let a2 = app.clone();
            set_b.connect_clicked(move |_| {
                close_center(&a2);
                spawn_detached("cosmic-settings", &["wireless"]);
            });
            dact.pack_start(&set_b, false, false, 0);
        }
        CenterView::Bluetooth => {
            dtitle.set_text("Bluetooth");
            let scan_b = make_icon_pill_btn("󰑐", "Scan 6s");
            scan_b.style_context().add_class("pill-btn");
            let a = app.clone();
            scan_b.connect_clicked(move |_| {
                trigger_inspector_refresh(&a, CenterView::Bluetooth, true)
            });
            dact.pack_start(&scan_b, false, false, 0);

            let (set_b, _) = make_glyph_btn("󰒓", "GeistMono Nerd Font 14", 20);
            set_b.style_context().add_class("icon-circle");
            set_b.set_tooltip_text(Some("Bluetooth Settings"));
            let a2 = app.clone();
            set_b.connect_clicked(move |_| {
                close_center(&a2);
                spawn_detached("cosmic-settings", &["bluetooth"]);
            });
            dact.pack_start(&set_b, false, false, 0);
        }
        CenterView::Battery => {
            dtitle.set_text("Battery & Power");
            let (set_b, _) = make_glyph_btn("󰒓", "GeistMono Nerd Font 14", 20);
            set_b.style_context().add_class("icon-circle");
            set_b.set_tooltip_text(Some("Power Settings"));
            let a2 = app.clone();
            set_b.connect_clicked(move |_| {
                close_center(&a2);
                spawn_detached("cosmic-settings", &["power"]);
            });
            dact.pack_start(&set_b, false, false, 0);
        }
        CenterView::Audio => {
            dtitle.set_text("Audio & Streams");
            let (set_b, _) = make_glyph_btn("󰒓", "GeistMono Nerd Font 14", 20);
            set_b.style_context().add_class("icon-circle");
            set_b.set_tooltip_text(Some("Sound Settings"));
            let a2 = app.clone();
            set_b.connect_clicked(move |_| {
                close_center(&a2);
                spawn_detached("cosmic-settings", &["sound"]);
            });
            dact.pack_start(&set_b, false, false, 0);
        }
        CenterView::Display => {
            dtitle.set_text("Display & Brightness");
            let (set_b, _) = make_glyph_btn("󰒓", "GeistMono Nerd Font 14", 20);
            set_b.style_context().add_class("icon-circle");
            set_b.set_tooltip_text(Some("Display Settings"));
            let a2 = app.clone();
            set_b.connect_clicked(move |_| {
                close_center(&a2);
                spawn_detached("cosmic-settings", &["displays"]);
            });
            dact.pack_start(&set_b, false, false, 0);
        }
        CenterView::Main | CenterView::Notifications => {}
    }

    dact.show_all();
    dbox.show_all();
    // GTK3 GtkStack ignores set_visible_child_name while child is hidden (e.g. before first show_all).
    if let Some(child) = stack.child_by_name("detail") {
        child.show_all();
    }
    stack.set_visible_child_name("detail");
    app.borrow_mut().sync_center_geometry(false);
    trigger_inspector_refresh(app, view, false);
}

fn trigger_inspector_refresh(app: &SharedApp, view: CenterView, force_scan: bool) {
    let tx = app.borrow().tx.clone();
    thread::spawn(move || match view {
        CenterView::Wifi => {
            let _ = tx.send(AppMsg::WifiDetails(query_wifi_details(force_scan)));
        }
        CenterView::Bluetooth => {
            let _ = tx.send(AppMsg::BluetoothDetails(query_bluetooth_details(force_scan)));
        }
        CenterView::Battery => {
            let _ = tx.send(AppMsg::BatteryDetails(query_battery_details()));
        }
        CenterView::Audio => {
            let _ = tx.send(AppMsg::AudioDetails(query_audio_details()));
        }
        CenterView::Display => {
            let _ = tx.send(AppMsg::DisplayDetails(query_display_details()));
        }
        CenterView::Main | CenterView::Notifications => {}
    });
}

fn open_center_view(app: &SharedApp, view: CenterView) {
    open_center_view_ex(app, view, false);
}

fn open_center_view_ex(app: &SharedApp, view: CenterView, from_clock: bool) {
    close_overflow(app);
    let (already_open, cur_view, cur_clock) = {
        let st = app.borrow();
        (st.center_open, st.center_view, st.clock_trigger)
    };
    if already_open {
        if cur_view == view && (view != CenterView::Main || cur_clock == from_clock) {
            close_center(app);
        } else {
            app.borrow_mut().clock_trigger = from_clock && view == CenterView::Main;
            switch_center_view(app, view);
        }
        return;
    }

    {
        let mut st = app.borrow_mut();
        st.center_open = true;
        st.clock_trigger = from_clock && view == CenterView::Main;
        st.center_anim.stop();
        if matches!(view, CenterView::Main | CenterView::Notifications) {
            st.unread_count = 0;
            st.sync_badge();
        }
        st.hide_toast();
        // Switch immediately without crossfade from previous view when opening from closed.
        st.center_stack.set_transition_duration(0);
    }
    show_bar(app, false);
    switch_center_view(app, view);

    let target_x = {
        let mut st = app.borrow_mut();
        st.sync_dock_highlights();
        st.backdrop_win.show_all();
        if !st.center_win.is_visible() {
            st.sync_center_geometry(false);
            st.center_anim.pos = st.center_x_hidden;
            st.center_anim.vel = 0.0;
            st.center_anim.active = true;
            st.center_anim.snapshot = None;
            st.center_layout
                .move_(&st.center_panel, st.center_x_shown as i32, 18);
            st.center_win.show_all();
        }
        st.center_stack.set_transition_duration(120);
        st.center_anim.invalidate_snap();
        st.sync_media_visibility();
        if !st.power_menu_open {
            st.power_strip.hide();
        }
        if !st.sink_menu_open {
            st.sink_list_box.hide();
        }
        st.sync_center_geometry(false);
        st.sync_overlay_margins();
        st.center_x_shown
    };

    refresh_audio_async(app);
    refresh_net_bt_power_async(app);
    rebuild_notification_list(app);
    app.borrow_mut().sync_center_geometry(false);
    run_spring(app, None, target_x, true, None);
}

fn close_center(app: &SharedApp) {
    let target_x = {
        let mut st = app.borrow_mut();
        if !st.center_open {
            return;
        }
        st.center_open = false;
        st.clock_trigger = false;
        st.power_menu_open = false;
        st.sink_menu_open = false;
        st.sink_expand_icon.set_text("󰍝");
        st.sync_dock_highlights();
        st.center_x_hidden
    };

    let app_done = app.clone();
    run_spring(
        app,
        None,
        target_x,
        false,
        Some(Box::new(move || {
            let need_hide = {
                let mut st = app_done.borrow_mut();
                if st.center_open {
                    return;
                }
                st.power_strip.hide();
                st.sink_list_box.hide();
                let cw = st.center_win.clone();
                st.hide_win(&cw);
                st.backdrop_win.hide();
                !st.pointer_on_any_bar() && !st.bar_pinned
            };
            if need_hide {
                schedule_hide(&app_done, 350);
            }
        })),
    );
}

fn toggle_center(app: &SharedApp) {
    if app.borrow().center_open {
        close_center(app);
    } else {
        open_center_view(app, CenterView::Main);
    }
}

fn render_wifi_details(app: &SharedApp, d: WifiDetails) {
    let (dbox, rx_rate, tx_rate) = {
        let mut st = app.borrow_mut();
        if st.center_view != CenterView::Wifi {
            return;
        }
        let now = now_secs();
        let (rx_r, tx_r) = if let Some((prev_t, prev_rx, prev_tx)) = st.last_net_sample {
            let dt = (now - prev_t).max(0.2);
            (
                d.rx_bytes.saturating_sub(prev_rx) as f64 / dt,
                d.tx_bytes.saturating_sub(prev_tx) as f64 / dt,
            )
        } else {
            (0.0, 0.0)
        };
        st.last_net_sample = Some((now, d.rx_bytes, d.tx_bytes));
        (st.detail_box.clone(), rx_r, tx_r)
    };
    clear_box(&dbox);

    // Hero card
    let hero = gtk::Box::new(gtk::Orientation::Vertical, 8);
    hero.style_context().add_class("glass-card");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let tcol = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let ssid_lbl = gtk::Label::new(Some(if !d.enabled {
        "Wi-Fi Disabled"
    } else if !d.ssid.is_empty() {
        &d.ssid
    } else {
        "Not Connected"
    }));
    ssid_lbl.set_xalign(0.0);
    ssid_lbl.style_context().add_class("inspector-title");
    let sub = if !d.enabled {
        "Radio turned off".into()
    } else if !d.ssid.is_empty() {
        format!(
            "{} • {}% • {} • {}",
            d.iface,
            d.signal,
            if d.freq.is_empty() { "Wi-Fi" } else { &d.freq },
            if d.rate.is_empty() { "Connected" } else { &d.rate }
        )
    } else {
        format!("{} • {}", d.iface, d.state)
    };
    let sub_lbl = gtk::Label::new(Some(&sub));
    sub_lbl.set_xalign(0.0);
    sub_lbl.style_context().add_class("inspector-sub");
    tcol.pack_start(&ssid_lbl, false, false, 0);
    tcol.pack_start(&sub_lbl, false, false, 0);

    let toggle_btn = gtk::Button::with_label(if d.enabled { "Turn Off" } else { "Turn On" });
    toggle_btn.style_context().add_class("pill-btn");
    set_class(&toggle_btn, "active", d.enabled);
    let a_tog = app.clone();
    let en = d.enabled;
    toggle_btn.connect_clicked(move |_| {
        spawn_detached("nmcli", &["radio", "wifi", if en { "off" } else { "on" }]);
        let a2 = a_tog.clone();
        glib::timeout_add_local_once(Duration::from_millis(750), move || {
            refresh_net_bt_power_async(&a2);
            trigger_inspector_refresh(&a2, CenterView::Wifi, false);
        });
    });

    top.pack_start(&tcol, true, true, 0);
    top.pack_end(&toggle_btn, false, false, 0);
    hero.pack_start(&top, false, false, 0);

    if !d.ssid.is_empty() {
        hero.pack_start(&make_divider(), false, false, 0);
        if !d.ipv4.is_empty() {
            hero.pack_start(&make_kv_row("IPv4 Address", &d.ipv4, Some("kv-accent")), false, false, 0);
        }
        if !d.gateway.is_empty() {
            hero.pack_start(&make_kv_row("Gateway", &d.gateway, None), false, false, 0);
        }
        if !d.dns.is_empty() {
            hero.pack_start(&make_kv_row("DNS", &d.dns, None), false, false, 0);
        }
        if !d.mac.is_empty() {
            hero.pack_start(&make_kv_row("MAC", &d.mac, None), false, false, 0);
        }
        if !d.security.is_empty() {
            hero.pack_start(&make_kv_row("Security", &d.security, None), false, false, 0);
        }
        hero.pack_start(
            &make_kv_row(
                "Live Speed",
                &format!("↓ {}   ↑ {}", format_rate(rx_rate), format_rate(tx_rate)),
                Some("kv-accent"),
            ),
            false,
            false,
            0,
        );
        hero.pack_start(
            &make_kv_row(
                "Total Data",
                &format!("↓ {}   ↑ {}", format_bytes(d.rx_bytes), format_bytes(d.tx_bytes)),
                None,
            ),
            false,
            false,
            0,
        );
        if !d.tailscale.is_empty() {
            hero.pack_start(
                &make_kv_row("Tailscale", &d.tailscale, Some("kv-good")),
                false,
                false,
                0,
            );
        }

        let disc_b = gtk::Button::with_label("Disconnect");
        disc_b.style_context().add_class("clear-btn");
        let iface_c = d.iface.clone();
        let a_disc = app.clone();
        disc_b.connect_clicked(move |_| {
            spawn_detached("nmcli", &["dev", "disconnect", &iface_c]);
            let a2 = a_disc.clone();
            glib::timeout_add_local_once(Duration::from_millis(600), move || {
                refresh_net_bt_power_async(&a2);
                trigger_inspector_refresh(&a2, CenterView::Wifi, false);
            });
        });
        let row_act = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row_act.pack_end(&disc_b, false, false, 0);
        hero.pack_start(&row_act, false, false, 0);
    }
    dbox.pack_start(&hero, false, false, 0);

    // Nearby networks
    if d.enabled {
        let list_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        list_card.style_context().add_class("glass-card");
        let hdr = gtk::Label::new(Some(&format!("Available Networks ({})", d.networks.len())));
        hdr.set_xalign(0.0);
        hdr.style_context().add_class("section-title");
        list_card.pack_start(&hdr, false, false, 0);

        for net in d.networks.into_iter().take(12) {
            let b = gtk::Button::new();
            b.style_context().add_class("sink-row");
            set_class(&b, "active", net.in_use);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let (name_row, _) = make_icon_text_box(
                if net.in_use { "󰄬" } else { "󰤨" },
                &net.ssid,
                "GeistMono Nerd Font 12",
                false,
                20,
            );
            let band = if net.freq.is_empty() {
                String::new()
            } else {
                format!(" • {}", net.freq)
            };
            let rate = if net.rate.is_empty() {
                String::new()
            } else {
                format!(" • {}", net.rate)
            };
            let meta_lbl = gtk::Label::new(Some(&format!(
                "{}%  {}{}{}",
                net.signal, net.security, band, rate
            )));
            meta_lbl.style_context().add_class("kv-label");
            row.pack_start(&name_row, true, true, 0);
            row.pack_end(&meta_lbl, false, false, 0);
            b.add(&row);

            if !net.in_use {
                let ssid_c = net.ssid.clone();
                let a_con = app.clone();
                b.connect_clicked(move |_| {
                    spawn_detached("nmcli", &["dev", "wifi", "connect", &ssid_c]);
                    let a2 = a_con.clone();
                    glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                        refresh_net_bt_power_async(&a2);
                        trigger_inspector_refresh(&a2, CenterView::Wifi, false);
                    });
                });
            }
            list_card.pack_start(&b, false, false, 0);
        }
        dbox.pack_start(&list_card, false, false, 0);
    }

    dbox.show_all();
    app.borrow_mut().sync_center_geometry(false);
}

fn render_bt_details(app: &SharedApp, d: BluetoothDetails) {
    let dbox = {
        let st = app.borrow();
        if st.center_view != CenterView::Bluetooth {
            return;
        }
        st.detail_box.clone()
    };
    clear_box(&dbox);

    let hero = gtk::Box::new(gtk::Orientation::Vertical, 8);
    hero.style_context().add_class("glass-card");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let tcol = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let title = gtk::Label::new(Some(if d.controller_name.is_empty() {
        "Bluetooth Adapter"
    } else {
        &d.controller_name
    }));
    title.set_xalign(0.0);
    title.style_context().add_class("inspector-title");
    let sub = gtk::Label::new(Some(&format!(
        "{} • {}",
        if d.powered { "Powered On" } else { "Powered Off" },
        if d.controller_mac.is_empty() { "Ready" } else { &d.controller_mac }
    )));
    sub.set_xalign(0.0);
    sub.style_context().add_class("inspector-sub");
    tcol.pack_start(&title, false, false, 0);
    tcol.pack_start(&sub, false, false, 0);

    let toggle_btn = gtk::Button::with_label(if d.powered { "Turn Off" } else { "Turn On" });
    toggle_btn.style_context().add_class("pill-btn");
    set_class(&toggle_btn, "active", d.powered);
    let a_tog = app.clone();
    let pwr = d.powered;
    toggle_btn.connect_clicked(move |_| {
        spawn_detached("bluetoothctl", &["power", if pwr { "off" } else { "on" }]);
        let a2 = a_tog.clone();
        glib::timeout_add_local_once(Duration::from_millis(750), move || {
            refresh_net_bt_power_async(&a2);
            trigger_inspector_refresh(&a2, CenterView::Bluetooth, false);
        });
    });

    top.pack_start(&tcol, true, true, 0);
    top.pack_end(&toggle_btn, false, false, 0);
    hero.pack_start(&top, false, false, 0);
    hero.pack_start(
        &make_kv_row("Discoverable", if d.discoverable { "Yes" } else { "No" }, None),
        false,
        false,
        0,
    );
    dbox.pack_start(&hero, false, false, 0);

    if d.powered {
        let dev_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        dev_card.style_context().add_class("glass-card");
        let hdr = gtk::Label::new(Some(&format!("Paired & Known Devices ({})", d.devices.len())));
        hdr.set_xalign(0.0);
        hdr.style_context().add_class("section-title");
        dev_card.pack_start(&hdr, false, false, 0);

        if d.devices.is_empty() {
            let empty = gtk::Label::new(Some("No paired devices"));
            empty.style_context().add_class("notif-empty");
            dev_card.pack_start(&empty, false, false, 0);
        }

        for dev in d.devices {
            let b = gtk::Button::new();
            b.style_context().add_class("sink-row");
            set_class(&b, "active", dev.connected);

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let ico = match dev.icon.as_str() {
                s if s.contains("mouse") => "󰍽",
                s if s.contains("head") || s.contains("audio") => "󰋋",
                s if s.contains("keyboard") => "󰌌",
                s if s.contains("phone") => "󰄜",
                _ => "󰂯",
            };
            let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let (n_row, _) = make_icon_text_box(ico, &dev.name, "GeistMono Nerd Font 12", false, 22);
            let m_lbl = gtk::Label::new(Some(&dev.mac));
            m_lbl.set_xalign(0.0);
            m_lbl.style_context().add_class("kv-label");
            col.pack_start(&n_row, false, false, 0);
            col.pack_start(&m_lbl, false, false, 0);

            let right_w: gtk::Widget = match (dev.connected, dev.battery, dev.paired) {
                (true, Some(bat), _) => {
                    let (r_box, r_lbl) = make_icon_text_box(
                        "󰁹",
                        &format!("{bat}%  •  Disconnect"),
                        "GeistMono Nerd Font 10.5",
                        false,
                        0,
                    );
                    r_box.set_spacing(5);
                    r_lbl.style_context().add_class("kv-accent");
                    r_box.upcast()
                }
                (true, None, _) => {
                    let r_lbl = gtk::Label::new(Some("Connected  •  Disconnect"));
                    r_lbl.style_context().add_class("kv-accent");
                    r_lbl.upcast()
                }
                (false, _, true) => {
                    let r_lbl = gtk::Label::new(Some("Paired  •  Connect"));
                    r_lbl.style_context().add_class("kv-label");
                    r_lbl.upcast()
                }
                (false, _, false) => {
                    let r_lbl = gtk::Label::new(Some("Connect"));
                    r_lbl.style_context().add_class("kv-label");
                    r_lbl.upcast()
                }
            };

            row.pack_start(&col, true, true, 0);
            row.pack_end(&right_w, false, false, 0);
            b.add(&row);

            let mac_c = dev.mac.clone();
            let conn_c = dev.connected;
            let a_dev = app.clone();
            b.connect_clicked(move |_| {
                spawn_detached(
                    "bluetoothctl",
                    &[if conn_c { "disconnect" } else { "connect" }, &mac_c],
                );
                let a2 = a_dev.clone();
                glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                    refresh_net_bt_power_async(&a2);
                    trigger_inspector_refresh(&a2, CenterView::Bluetooth, false);
                });
            });
            dev_card.pack_start(&b, false, false, 0);
        }
        dbox.pack_start(&dev_card, false, false, 0);
    }

    dbox.show_all();
    app.borrow_mut().sync_center_geometry(false);
}

fn render_battery_details(app: &SharedApp, d: BatteryDetails) {
    let dbox = {
        let st = app.borrow();
        if st.center_view != CenterView::Battery {
            return;
        }
        st.detail_box.clone()
    };
    clear_box(&dbox);

    if !d.present {
        let empty = gtk::Label::new(Some("No system battery detected"));
        empty.style_context().add_class("notif-empty");
        dbox.pack_start(&empty, false, false, 0);
        dbox.show_all();
        return;
    }

    let hero = gtk::Box::new(gtk::Orientation::Vertical, 8);
    hero.style_context().add_class("glass-card");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let pct_lbl = gtk::Label::new(Some(&format!("{}%", d.capacity)));
    pct_lbl.set_xalign(0.0);
    pct_lbl.style_context().add_class("inspector-big");
    let tcol = gtk::Box::new(gtk::Orientation::Vertical, 2);
    tcol.set_valign(gtk::Align::Center);
    let st_lbl = gtk::Label::new(Some(&format!("{} • {}", d.status, d.time_str)));
    st_lbl.set_xalign(1.0);
    st_lbl.style_context().add_class("kv-accent");
    let ac_lbl = gtk::Label::new(Some(if d.ac_online || d.usbc_online {
        "AC Power Connected"
    } else {
        "Running on Battery"
    }));
    ac_lbl.set_xalign(1.0);
    ac_lbl.style_context().add_class("inspector-sub");
    tcol.pack_start(&st_lbl, false, false, 0);
    tcol.pack_start(&ac_lbl, false, false, 0);
    top.pack_start(&pct_lbl, false, false, 0);
    top.pack_end(&tcol, true, true, 0);
    hero.pack_start(&top, false, false, 0);

    let pbar = gtk::ProgressBar::new();
    pbar.style_context().add_class("glass-progress");
    pbar.set_fraction((d.capacity as f64 / 100.0).clamp(0.0, 1.0));
    hero.pack_start(&pbar, false, false, 0);
    dbox.pack_start(&hero, false, false, 0);

    let stats = gtk::Box::new(gtk::Orientation::Vertical, 5);
    stats.style_context().add_class("glass-card");
    let draw_label = if d.status == "Charging" {
        "Charge Rate"
    } else {
        "Power Draw"
    };
    stats.pack_start(
        &make_kv_row(draw_label, &format!("{:.1} W", d.power_w), Some("kv-accent")),
        false,
        false,
        0,
    );
    stats.pack_start(
        &make_kv_row(
            "Voltage / Current",
            &format!("{:.2} V  •  {:.2} A", d.voltage_v, d.current_a),
            None,
        ),
        false,
        false,
        0,
    );
    stats.pack_start(
        &make_kv_row(
            "Energy Remaining",
            &format!("{:.1} / {:.1} Wh", d.energy_now_wh, d.energy_full_wh),
            None,
        ),
        false,
        false,
        0,
    );
    let health_cls = if d.health_pct >= 80 {
        Some("kv-good")
    } else {
        Some("kv-warn")
    };
    stats.pack_start(
        &make_kv_row(
            "Battery Health",
            &format!("{}%  (Design {:.1} Wh)", d.health_pct, d.energy_design_wh),
            health_cls,
        ),
        false,
        false,
        0,
    );
    if let Some(cycles) = d.cycle_count {
        stats.pack_start(&make_kv_row("Cycle Count", &cycles.to_string(), None), false, false, 0);
    }
    stats.pack_start(
        &make_kv_row(
            "Hardware",
            &format!("{} {} ({})", d.manufacturer, d.model, d.technology),
            None,
        ),
        false,
        false,
        0,
    );
    dbox.pack_start(&stats, false, false, 0);

    // Power Profile segmented control
    let prof_card = gtk::Box::new(gtk::Orientation::Vertical, 7);
    prof_card.style_context().add_class("glass-card");
    let phdr = gtk::Label::new(Some("Power Profile"));
    phdr.set_xalign(0.0);
    phdr.style_context().add_class("section-title");
    prof_card.pack_start(&phdr, false, false, 0);

    let prow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    prow.set_homogeneous(true);
    let prow_btns: Rc<RefCell<Vec<(&'static str, gtk::Button)>>> = Rc::new(RefCell::new(Vec::new()));
    for (key, ico, lbl) in [
        ("power-saver", "󰌪", "Saver"),
        ("balanced", "󰾅", "Balanced"),
        ("performance", "󰓅", "Perf"),
    ] {
        let b = make_icon_pill_btn(ico, lbl);
        b.style_context().add_class("pill-btn");
        set_class(&b, "active", d.profile == key);
        prow_btns.borrow_mut().push((key, b.clone()));
        let btns_c = prow_btns.clone();
        let a_p = app.clone();
        b.connect_clicked(move |_| {
            for (k, btn) in btns_c.borrow().iter() {
                set_class(btn, "active", *k == key);
            }
            {
                let mut st = a_p.borrow_mut();
                st.power_profile = key.to_string();
                st.last_btn_anim_ts = now_secs();
                let (p_ico, p_sub, p_act) = match key {
                    "power-saver" => ("󰌪", "Power Saver", false),
                    "performance" => ("󰓅", "Performance", true),
                    _ => ("󰾅", "Balanced", true),
                };
                st.qs_power.icon.set_text(p_ico);
                set_class(&st.qs_power.shell, "active", p_act);
                st.qs_power.sub.set_text(p_sub);
            }
            spawn_detached("powerprofilesctl", &["set", key]);
            let a2 = a_p.clone();
            glib::timeout_add_local_once(Duration::from_millis(360), move || {
                refresh_net_bt_power_async(&a2);
                trigger_inspector_refresh(&a2, CenterView::Battery, false);
            });
        });
        prow.pack_start(&b, true, true, 0);
    }
    prof_card.pack_start(&prow, false, false, 0);
    dbox.pack_start(&prof_card, false, false, 0);

    if !d.extras.is_empty() {
        let ex_card = gtk::Box::new(gtk::Orientation::Vertical, 5);
        ex_card.style_context().add_class("glass-card");
        let eh = gtk::Label::new(Some("Connected Batteries"));
        eh.set_xalign(0.0);
        eh.style_context().add_class("section-title");
        ex_card.pack_start(&eh, false, false, 0);
        for ex in d.extras {
            ex_card.pack_start(
                &make_kv_row(&ex.name, &format!("{}% ({})", ex.pct, ex.status), None),
                false,
                false,
                0,
            );
        }
        dbox.pack_start(&ex_card, false, false, 0);
    }

    dbox.show_all();
    app.borrow_mut().sync_center_geometry(false);
}

fn render_audio_details(app: &SharedApp, d: AudioDetails) {
    let dbox = {
        let st = app.borrow();
        if st.center_view != CenterView::Audio {
            return;
        }
        st.detail_box.clone()
    };
    clear_box(&dbox);

    // Output devices
    let out_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    out_card.style_context().add_class("glass-card");
    let oh = gtk::Label::new(Some(&format!("Output Devices ({})", d.sinks.len())));
    oh.set_xalign(0.0);
    oh.style_context().add_class("section-title");
    out_card.pack_start(&oh, false, false, 0);
    for s in d.sinks {
        let b = gtk::Button::new();
        b.style_context().add_class("sink-row");
        set_class(&b, "active", s.is_default);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        let (top, _) = make_icon_text_box(
            if s.is_default { "󰄬" } else { "󰓃" },
            &truncate(&s.desc, 34),
            "GeistMono Nerd Font 12",
            false,
            0,
        );
        let sub = gtk::Label::new(Some(&format!(
            "{}{} • {} • {}",
            s.vol_pct,
            if s.muted { "% (Muted)" } else { "%" },
            if s.active_port.is_empty() { "default" } else { &s.active_port },
            s.spec
        )));
        sub.set_xalign(0.0);
        sub.style_context().add_class("kv-label");
        col.pack_start(&top, false, false, 0);
        col.pack_start(&sub, false, false, 0);
        b.add(&col);

        let name = s.name.clone();
        let a_s = app.clone();
        b.connect_clicked(move |_| {
            spawn_detached("pactl", &["set-default-sink", &name]);
            let a2 = a_s.clone();
            glib::timeout_add_local_once(Duration::from_millis(160), move || {
                refresh_audio_async(&a2);
                trigger_inspector_refresh(&a2, CenterView::Audio, false);
            });
        });
        out_card.pack_start(&b, false, false, 0);
    }
    dbox.pack_start(&out_card, false, false, 0);

    // Input devices
    let in_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    in_card.style_context().add_class("glass-card");
    let ih = gtk::Label::new(Some(&format!("Input Microphones ({})", d.sources.len())));
    ih.set_xalign(0.0);
    ih.style_context().add_class("section-title");
    in_card.pack_start(&ih, false, false, 0);
    for src in d.sources {
        let b = gtk::Button::new();
        b.style_context().add_class("sink-row");
        set_class(&b, "active", src.is_default);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        let (top, _) = make_icon_text_box(
            if src.is_default { "󰄬" } else { "󰍬" },
            &truncate(&src.desc, 34),
            "GeistMono Nerd Font 12",
            false,
            0,
        );
        let sub = gtk::Label::new(Some(&format!(
            "{}{} • {}",
            src.vol_pct,
            if src.muted { "% (Muted)" } else { "%" },
            src.spec
        )));
        sub.set_xalign(0.0);
        sub.style_context().add_class("kv-label");
        col.pack_start(&top, false, false, 0);
        col.pack_start(&sub, false, false, 0);
        b.add(&col);

        let name = src.name.clone();
        let a_s = app.clone();
        b.connect_clicked(move |_| {
            spawn_detached("pactl", &["set-default-source", &name]);
            let a2 = a_s.clone();
            glib::timeout_add_local_once(Duration::from_millis(160), move || {
                refresh_audio_async(&a2);
                trigger_inspector_refresh(&a2, CenterView::Audio, false);
            });
        });
        in_card.pack_start(&b, false, false, 0);
    }
    dbox.pack_start(&in_card, false, false, 0);

    // Per-app audio streams
    let st_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    st_card.style_context().add_class("glass-card");
    let sh = gtk::Label::new(Some(&format!("Active App Streams ({})", d.streams.len())));
    sh.set_xalign(0.0);
    sh.style_context().add_class("section-title");
    st_card.pack_start(&sh, false, false, 0);
    if d.streams.is_empty() {
        let empty = gtk::Label::new(Some("No apps currently playing audio"));
        empty.style_context().add_class("notif-empty");
        st_card.pack_start(&empty, false, false, 0);
    } else {
        for s in d.streams {
            let box_row = gtk::Box::new(gtk::Orientation::Vertical, 4);
            box_row.style_context().add_class("detail-row");
            let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let lbl = gtk::Label::new(Some(&truncate(
                &if s.media_name.is_empty() {
                    s.app_name.clone()
                } else {
                    format!("{} — {}", s.app_name, s.media_name)
                },
                32,
            )));
            lbl.set_xalign(0.0);
            lbl.style_context().add_class("kv-val");
            let (mute_b, _) = make_glyph_btn(
                if s.muted { "󰖁" } else { "󰕾" },
                "GeistMono Nerd Font 14",
                20,
            );
            mute_b.style_context().add_class("slider-icon-btn");
            set_class(&mute_b, "muted", s.muted);
            let idx = s.index;
            let a_m = app.clone();
            mute_b.connect_clicked(move |_| {
                spawn_detached("pactl", &["set-sink-input-mute", &idx.to_string(), "toggle"]);
                let a2 = a_m.clone();
                glib::timeout_add_local_once(Duration::from_millis(120), move || {
                    trigger_inspector_refresh(&a2, CenterView::Audio, false);
                });
            });
            hdr.pack_start(&lbl, true, true, 0);
            hdr.pack_end(&mute_b, false, false, 0);
            box_row.pack_start(&hdr, false, false, 0);

            let sc = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
            sc.set_draw_value(false);
            sc.style_context().add_class("glass-scale");
            sc.set_value(s.vol_pct.min(100) as f64);
            sc.connect_value_changed(move |scale| {
                let v = scale.value().round() as i32;
                spawn_detached(
                    "pactl",
                    &["set-sink-input-volume", &idx.to_string(), &format!("{v}%")],
                );
            });
            box_row.pack_start(&sc, false, false, 0);
            st_card.pack_start(&box_row, false, false, 0);
        }
    }
    dbox.pack_start(&st_card, false, false, 0);

    dbox.show_all();
    app.borrow_mut().sync_center_geometry(false);
}

fn render_display_details(app: &SharedApp, d: DisplayDetails) {
    let (dbox, cur_pct) = {
        let st = app.borrow();
        if st.center_view != CenterView::Display {
            return;
        }
        (st.detail_box.clone(), st.bri_pct)
    };
    clear_box(&dbox);

    let bri_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    bri_card.style_context().add_class("glass-card");
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let hl = gtk::Label::new(Some("Display Brightness"));
    hl.set_xalign(0.0);
    hl.style_context().add_class("section-title");
    let pv = gtk::Label::new(Some(&format!("{cur_pct}%")));
    pv.style_context().add_class("kv-accent");
    hdr.pack_start(&hl, true, true, 0);
    hdr.pack_end(&pv, false, false, 0);
    bri_card.pack_start(&hdr, false, false, 0);

    let sc = gtk::Scale::with_range(gtk::Orientation::Horizontal, 5.0, 100.0, 1.0);
    sc.set_draw_value(false);
    sc.style_context().add_class("glass-scale");
    sc.style_context().add_class("brightness");
    sc.set_value(cur_pct.max(5) as f64);
    let a_sc = app.clone();
    let pv_c = pv.clone();
    sc.connect_value_changed(move |scale| {
        let v = scale.value().round() as i32;
        pv_c.set_text(&format!("{v}%"));
        a_sc.borrow().set_brightness_pct(v);
    });
    bri_card.pack_start(&sc, false, false, 0);

    let presets = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    presets.set_homogeneous(true);
    for p in [15, 35, 60, 85, 100] {
        let b = gtk::Button::with_label(&format!("{p}%"));
        b.style_context().add_class("pill-btn");
        set_class(&b, "active", (cur_pct - p).abs() <= 4);
        let a_p = app.clone();
        let sc_c = sc.clone();
        b.connect_clicked(move |_| {
            sc_c.set_value(p as f64);
            a_p.borrow().set_brightness_pct(p);
        });
        presets.pack_start(&b, true, true, 0);
    }
    bri_card.pack_start(&presets, false, false, 0);
    if !d.backlight_name.is_empty() {
        bri_card.pack_start(
            &make_kv_row(
                "Backlight Driver",
                &format!("{} ({} / {})", d.backlight_name, d.backlight_cur, d.backlight_max),
                None,
            ),
            false,
            false,
            0,
        );
    }
    dbox.pack_start(&bri_card, false, false, 0);

    for disp in d.displays {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 5);
        card.style_context().add_class("glass-card");
        let title = gtk::Label::new(Some(&format!(
            "{} — {}",
            disp.output,
            if disp.model.is_empty() { "Monitor" } else { &disp.model }
        )));
        title.set_xalign(0.0);
        title.style_context().add_class("section-title");
        card.pack_start(&title, false, false, 0);
        if !disp.make.is_empty() {
            card.pack_start(&make_kv_row("Panel Make", &disp.make, None), false, false, 0);
        }
        if !disp.current_mode.is_empty() {
            card.pack_start(
                &make_kv_row("Mode", &disp.current_mode, Some("kv-accent")),
                false,
                false,
                0,
            );
        }
        if !disp.scale.is_empty() {
            card.pack_start(&make_kv_row("Scale", &disp.scale, None), false, false, 0);
        }
        if !disp.physical.is_empty() {
            card.pack_start(
                &make_kv_row("Physical Size", &disp.physical, None),
                false,
                false,
                0,
            );
        }
        if !disp.adaptive_sync.is_empty() {
            card.pack_start(
                &make_kv_row("Adaptive Sync", &disp.adaptive_sync, None),
                false,
                false,
                0,
            );
        }
        dbox.pack_start(&card, false, false, 0);
    }

    dbox.show_all();
    app.borrow_mut().sync_center_geometry(false);
}

fn toggle_dnd(app: &SharedApp) {
    let rebuild_empty = {
        let mut st = app.borrow_mut();
        st.dnd = !st.dnd;
        let dnd = st.dnd;
        st.last_btn_anim_ts = now_secs();
        set_class(&st.qs_dnd.shell, "active", dnd);
        st.qs_dnd.sub.set_text(if dnd { "Quiet" } else { "Alerts On" });
        st.qs_dnd.icon.set_text(if dnd { "󰂛" } else { "󰂚" });
        if let Some(ref btn) = st.notif_dnd_btn {
            set_class(btn, "active", dnd);
        }
        if dnd {
            st.hide_toast();
        }
        st.sync_badge();
        st.center_view == CenterView::Notifications && st.notifications.is_empty()
    };
    if rebuild_empty {
        render_notifications_details(app);
    }
}

fn render_notifications_details(app: &SharedApp) {
    let (dbox, dtitle, dact, items, dnd, has_dnd_btn) = {
        let st = app.borrow();
        if st.center_view != CenterView::Notifications {
            return;
        }
        (
            st.detail_box.clone(),
            st.detail_title_lbl.clone(),
            st.detail_actions_box.clone(),
            st.notifications.clone(),
            st.dnd,
            st.notif_dnd_btn.is_some(),
        )
    };
    dtitle.set_text(&if items.is_empty() {
        "Notifications".to_string()
    } else {
        format!("Notifications ({})", items.len())
    });

    if !has_dnd_btn {
        clear_box(&dact);
        let dnd_btn = make_icon_pill_btn("󰂛", "DND");
        dnd_btn.style_context().add_class("pill-btn");
        set_class(&dnd_btn, "active", dnd);
        let a = app.clone();
        dnd_btn.connect_clicked(move |_| toggle_dnd(&a));
        dact.pack_start(&dnd_btn, false, false, 0);
        app.borrow_mut().notif_dnd_btn = Some(dnd_btn);

        if !items.is_empty() {
            let clear_b = gtk::Button::with_label("Clear all");
            clear_b.style_context().add_class("pill-btn");
            let a2 = app.clone();
            clear_b.connect_clicked(move |_| clear_all_notifications(&a2));
            dact.pack_start(&clear_b, false, false, 0);
        }
        dact.show_all();
    } else {
        if let Some(ref btn) = app.borrow().notif_dnd_btn {
            set_class(btn, "active", dnd);
        }
        let dact_children = dact.children();
        if items.is_empty() && dact_children.len() > 1 {
            dact.remove(&dact_children[1]);
        } else if !items.is_empty() && dact_children.len() == 1 {
            let clear_b = gtk::Button::with_label("Clear all");
            clear_b.style_context().add_class("pill-btn");
            let a2 = app.clone();
            clear_b.connect_clicked(move |_| clear_all_notifications(&a2));
            dact.pack_start(&clear_b, false, false, 0);
            dact.show_all();
        }
    }

    clear_box(&dbox);
    if items.is_empty() {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
        card.style_context().add_class("glass-card");
        let (headline, hl_lbl) = make_icon_text_box(
            if dnd { "󰂛" } else { "󰂚" },
            if dnd {
                "Do Not Disturb active"
            } else {
                "All caught up"
            },
            "GeistMono Nerd Font 13",
            true,
            0,
        );
        hl_lbl.style_context().add_class("section-title");
        let sub = gtk::Label::new(Some(if dnd {
            "Alerts are muted until you turn DND off"
        } else {
            "Incoming app notifications will appear here"
        }));
        sub.style_context().add_class("inspector-sub");
        card.pack_start(&headline, false, false, 0);
        card.pack_start(&sub, false, false, 0);
        dbox.pack_start(&card, false, false, 0);
    } else {
        for item in &items {
            let a = app.clone();
            let w = make_notif_widget(item, move |nid| dismiss_notification(&a, nid));
            dbox.pack_start(&w, false, false, 0);
        }
    }
    dbox.show_all();
    app.borrow_mut().sync_center_geometry(false);
}

fn update_app_tile_tooltip(
    apps: &AppRegistry,
    btn: &gtk::Button,
    raw_id: &str,
    wins: &[ffi::ToplevelInfo],
) {
    let name = apps
        .resolve(raw_id)
        .map(|a| a.display_name().to_string())
        .unwrap_or_else(|| raw_id.to_string());
    if !wins.is_empty() {
        let titles: String = wins
            .iter()
            .take(2)
            .map(|w| truncate(if w.title.is_empty() { &name } else { &w.title }, 36))
            .collect::<Vec<_>>()
            .join(" • ");
        btn.set_tooltip_text(Some(&format!(
            "{name}\n{titles}\nClick: Focus • Middle-click: New window"
        )));
    } else {
        btn.set_tooltip_text(Some(&name));
    }
}

fn partition_dock_entries(
    entries: Vec<DockEntry>,
    cap: usize,
) -> (Vec<DockEntry>, Vec<DockEntry>) {
    if cap == 0 || entries.len() <= cap {
        return (entries, Vec::new());
    }
    let limit = cap.saturating_sub(1).max(1);
    let mut keep = vec![false; entries.len()];
    let mut kept = 0usize;

    // Keep focused and running apps visible on the dock first so open unpinned apps are never buried.
    for (i, (_, _, wins)) in entries.iter().enumerate() {
        if kept >= limit {
            break;
        }
        if wins.iter().any(|w| w.active) {
            keep[i] = true;
            kept += 1;
        }
    }
    for (i, (_, _, wins)) in entries.iter().enumerate() {
        if kept >= limit {
            break;
        }
        if !keep[i] && !wins.is_empty() {
            keep[i] = true;
            kept += 1;
        }
    }
    for (i, _) in entries.iter().enumerate() {
        if kept >= limit {
            break;
        }
        if !keep[i] {
            keep[i] = true;
            kept += 1;
        }
    }

    let mut visible = Vec::with_capacity(limit);
    let mut overflow = Vec::with_capacity(entries.len().saturating_sub(limit));
    for (i, entry) in entries.into_iter().enumerate() {
        if keep[i] {
            visible.push(entry);
        } else {
            overflow.push(entry);
        }
    }
    (visible, overflow)
}

fn activate_or_launch_app(
    app: &SharedApp,
    key: &str,
    raw_id: &str,
    idxs: &[i32],
    force_new: bool,
) {
    if !force_new && !idxs.is_empty() {
        let mut s = app.borrow_mut();
        let entry = s.app_cycle_idx.entry(key.to_string()).or_insert(0);
        let pos = *entry % idxs.len();
        *entry = (pos + 1) % idxs.len();
        s.bridge.activate_toplevel(idxs[pos]);
    } else {
        launch_app(app, raw_id);
    }
}

fn close_overflow(app: &SharedApp) {
    let need_hide = {
        let mut st = app.borrow_mut();
        if !st.overflow_open {
            return;
        }
        st.overflow_open = false;
        for dock in &mut st.docks {
            set_class(&dock.overflow_btn, "active", false);
            dock.anim.invalidate_snap();
        }
        let ow = st.overflow_win.clone();
        st.hide_win(&ow);
        if !st.center_open {
            st.backdrop_win.hide();
        }
        !st.pointer_on_any_bar() && !st.center_open && !st.bar_pinned
    };
    if need_hide {
        schedule_hide(app, 350);
    }
}

fn toggle_overflow(app: &SharedApp) {
    if app.borrow().overflow_open {
        close_overflow(app);
        return;
    }
    if app.borrow().overflow_apps.is_empty() {
        return;
    }
    close_center(app);
    show_bar(app, false);
    rebuild_overflow_list(app);
    let mut st = app.borrow_mut();
    st.overflow_open = true;
    for dock in &mut st.docks {
        set_class(&dock.overflow_btn, "active", true);
        dock.anim.invalidate_snap();
    }
    st.sync_overlay_margins();
    st.backdrop_win.show_all();
    st.overflow_win.show_all();
}

fn rebuild_overflow_list(app: &SharedApp) {
    let (list_box, title_lbl, items) = {
        let st = app.borrow();
        (
            st.overflow_list_box.clone(),
            st.overflow_title_lbl.clone(),
            st.overflow_apps.clone(),
        )
    };
    title_lbl.set_text(&format!("More Apps ({})", items.len()));
    clear_box(&list_box);

    for item in items {
        let b = gtk::Button::new();
        b.style_context().add_class("sink-row");
        let is_running = !item.wins.is_empty();
        let is_focused = item.wins.iter().any(|w| w.active);
        set_class(&b, "active", is_focused);

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let (icon_img, name) = {
            let mut st = app.borrow_mut();
            let img = st.apps.make_icon_widget(&item.raw_id, 28);
            let nm = st
                .apps
                .resolve(&item.raw_id)
                .map(|a| a.display_name().to_string())
                .unwrap_or_else(|| item.raw_id.clone());
            (img, nm)
        };
        let lbl = gtk::Label::new(Some(&truncate(&name, 22)));
        lbl.set_xalign(0.0);
        row.pack_start(&icon_img, false, false, 0);
        row.pack_start(&lbl, true, true, 0);
        if is_running {
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.set_valign(gtk::Align::Center);
            dot.style_context().add_class("overflow-dot");
            set_class(&dot, "focused", is_focused);
            row.pack_end(&dot, false, false, 0);
        }
        b.add(&row);
        update_app_tile_tooltip(&app.borrow().apps, &b, &item.raw_id, &item.wins);

        let idxs: Vec<i32> = item.wins.iter().map(|w| w.idx).collect();
        let key_c = item.key.clone();
        let raw_c = item.raw_id.clone();
        let app_c = app.clone();
        b.connect_button_press_event(move |_, ev| {
            let shift = ev.state().contains(gdk::ModifierType::SHIFT_MASK);
            if ev.button() == 2 || (ev.button() == 1 && shift) {
                activate_or_launch_app(&app_c, &key_c, &raw_c, &idxs, true);
                close_overflow(&app_c);
                return glib::Propagation::Stop;
            }
            if ev.button() == 1 {
                activate_or_launch_app(&app_c, &key_c, &raw_c, &idxs, false);
                close_overflow(&app_c);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        list_box.pack_start(&b, false, false, 0);
    }
    list_box.show_all();
}

fn rebuild_apps_dock(app: &SharedApp) {
    let mut st = app.borrow_mut();

    let toplevels = st.bridge.toplevels();
    let mut running_by_key: HashMap<String, Vec<ffi::ToplevelInfo>> = HashMap::new();
    let mut extra_order: Vec<(String, String)> = Vec::new();
    let mut seen_extra: HashSet<String> = HashSet::new();

    for tl in toplevels {
        let raw_id = if !tl.app_id.is_empty() {
            tl.app_id.clone()
        } else if !tl.title.is_empty() {
            format!("window:{}", tl.title.to_ascii_lowercase())
        } else {
            continue;
        };
        let key = st.apps.canonical_key(&raw_id);
        running_by_key
            .entry(key.clone())
            .or_default()
            .push(tl);
        if seen_extra.insert(key.clone()) {
            extra_order.push((key, raw_id));
        }
    }

    let mut shown_keys: HashSet<String> = HashSet::new();
    let mut entries: Vec<DockEntry> = Vec::new();

    let favs = st.favorites.clone();
    for fav in favs {
        let key = st.apps.canonical_key(&fav);
        if shown_keys.insert(key.clone()) {
            let wins = running_by_key.remove(&key).unwrap_or_default();
            entries.push((key, fav, wins));
        }
    }
    for (key, aid) in extra_order {
        if shown_keys.insert(key.clone()) {
            let wins = running_by_key.remove(&key).unwrap_or_default();
            entries.push((key, aid, wins));
        }
    }

    let (visible_entries, overflow_entries) = partition_dock_entries(entries, st.dock_apps_cap);
    st.overflow_apps = overflow_entries
        .into_iter()
        .map(|(key, raw_id, wins)| OverflowAppEntry { key, raw_id, wins })
        .collect();

    let ov_count = st.overflow_apps.len();
    if ov_count == 0 && st.overflow_open {
        st.overflow_open = false;
        let ow = st.overflow_win.clone();
        st.hide_win(&ow);
        if !st.center_open {
            st.backdrop_win.hide();
        }
    }

    let dock_count = st.docks.len();
    for idx in 0..dock_count {
        let dock_visible = st.docks[idx].visible;
        if ov_count == 0 {
            st.docks[idx].overflow_btn.hide();
            set_class(&st.docks[idx].overflow_btn, "active", false);
        } else {
            st.docks[idx]
                .overflow_btn
                .set_tooltip_text(Some(&format!("{ov_count} more apps")));
            if dock_visible {
                reveal_widget(st.docks[idx].overflow_btn.upcast_ref());
            }
        }

        // Update existing buttons in place when app list order is unchanged so hover/focus fade smoothly.
        let same_order = st.docks[idx].dock_apps.len() == visible_entries.len()
            && st.docks[idx]
                .dock_apps
                .iter()
                .zip(visible_entries.iter())
                .all(|(slot, (k, _, _))| slot.key == *k);
        if same_order {
            for (bidx, (_, _, wins)) in visible_entries.iter().enumerate() {
                let is_running = !wins.is_empty();
                let is_focused = wins.iter().any(|w| w.active);
                let (btn, dot, raw_id, win_indices) = {
                    let slot = &st.docks[idx].dock_apps[bidx];
                    (
                        slot.btn.clone(),
                        slot.dot.clone(),
                        slot.raw_id.clone(),
                        slot.win_indices.clone(),
                    )
                };
                set_class(&btn, "running", is_running);
                set_class(&btn, "focused", is_focused);
                set_class(&dot, "focused", is_focused);
                set_class(&dot, "running", !is_focused && is_running);
                *win_indices.borrow_mut() = wins.iter().map(|w| w.idx).collect();
                update_app_tile_tooltip(&st.apps, &btn, &raw_id, wins);
            }
            st.docks[idx].anim.invalidate_snap();
            continue;
        }

        let apps_box = st.docks[idx].apps_box.clone();
        clear_box(&apps_box);
        st.docks[idx].dock_apps.clear();

        let mut new_slots = Vec::with_capacity(visible_entries.len());
        for (key, raw_id, wins) in &visible_entries {
            let btn = gtk::Button::new();
            btn.style_context().add_class("app-tile");
            let is_running = !wins.is_empty();
            let is_focused = wins.iter().any(|w| w.active);
            if is_running {
                btn.style_context().add_class("running");
            }
            if is_focused {
                btn.style_context().add_class("focused");
            }

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 3);
            let icon_img = st.apps.make_icon_widget(raw_id, 36);
            icon_img.set_halign(gtk::Align::Center);
            icon_img.set_valign(gtk::Align::Center);

            let dot = gtk::Box::new(gtk::Orientation::Vertical, 0);
            dot.set_valign(gtk::Align::Center);
            dot.style_context().add_class("app-dot");
            if is_focused {
                dot.style_context().add_class("focused");
            } else if is_running {
                dot.style_context().add_class("running");
            }

            row.pack_start(&icon_img, true, true, 0);
            row.pack_end(&dot, false, false, 0);
            btn.add(&row);

            update_app_tile_tooltip(&st.apps, &btn, raw_id, wins);

            let win_indices = Rc::new(RefCell::new(wins.iter().map(|w| w.idx).collect::<Vec<i32>>()));
            let win_c = win_indices.clone();
            let raw_c = raw_id.clone();
            let key_c = key.clone();
            let app_c = app.clone();
            btn.connect_button_press_event(move |_, ev| {
                let shift = ev.state().contains(gdk::ModifierType::SHIFT_MASK);
                if ev.button() == 2 || (ev.button() == 1 && shift) {
                    activate_or_launch_app(&app_c, &key_c, &raw_c, &win_c.borrow(), true);
                    return glib::Propagation::Stop;
                }
                if ev.button() == 1 {
                    activate_or_launch_app(&app_c, &key_c, &raw_c, &win_c.borrow(), false);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });

            apps_box.pack_start(&btn, false, false, 0);
            new_slots.push(DockAppSlot {
                key: key.clone(),
                raw_id: raw_id.clone(),
                btn,
                dot,
                win_indices,
            });
        }
        st.docks[idx].dock_apps = new_slots;
        apps_box.show_all();
        st.docks[idx].anim.invalidate_snap();
    }

    let need_ov = st.overflow_open;
    st.sync_dock_geometry(true);
    drop(st);
    if need_ov {
        rebuild_overflow_list(app);
    }
}

fn launch_app(app: &SharedApp, raw_id: &str) {
    let resolved = app.borrow().apps.resolve(raw_id);
    if let Some(info) = resolved {
        if let Some(desktop_id) = info.id() {
            let id_str = desktop_id.to_string();
            // Run launched apps in their own user scope so restarting liquidbar never terminates them.
            if Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--", "gtk-launch", &id_str])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok()
            {
                return;
            }
        }
        if info.launch(&[], gio::AppLaunchContext::NONE).is_ok() {
            return;
        }
    }
    spawn_detached("gtk-launch", &[raw_id]);
}

fn rebuild_sink_list(app: &SharedApp) {
    let (box_w, sinks, default_sink) = {
        let st = app.borrow();
        (
            st.sink_list_box.clone(),
            st.sinks.clone(),
            st.default_sink.clone(),
        )
    };
    clear_box(&box_w);

    for s in sinks {
        let active = s.name == default_sink;
        let b = gtk::Button::new();
        let (row, _) = make_icon_text_box(
            if active { "󰄬" } else { "󰓃" },
            &truncate(&s.desc, 34),
            "GeistMono Nerd Font 12",
            false,
            0,
        );
        b.add(&row);
        b.style_context().add_class("sink-row");
        if active {
            b.style_context().add_class("active");
        }
        let name = s.name;
        let app_c = app.clone();
        b.connect_clicked(move |_| {
            spawn_detached("pactl", &["set-default-sink", &name]);
            let app_r = app_c.clone();
            glib::timeout_add_local_once(Duration::from_millis(150), move || {
                refresh_audio_async(&app_r);
            });
        });
        box_w.pack_start(&b, false, false, 0);
    }
    if box_w.children().is_empty() {
        let lbl = gtk::Label::new(Some("No audio outputs found"));
        lbl.style_context().add_class("notif-empty");
        box_w.pack_start(&lbl, false, false, 0);
    }
    reveal_widget(box_w.upcast_ref());
    app.borrow_mut().sync_center_geometry(true);
}

fn make_notif_widget<F>(item: &NotificationItem, dismiss_cb: F) -> gtk::Box
where
    F: Fn(u64) + 'static,
{
    let card = gtk::Box::new(gtk::Orientation::Vertical, 3);
    card.style_context().add_class("notif-item");
    if item.urgency >= 2 {
        card.style_context().add_class("critical");
    }

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let app_lbl = gtk::Label::new(Some(&truncate(&item.app, 22)));
    app_lbl.set_xalign(0.0);
    app_lbl.style_context().add_class("notif-app");

    let t_lbl = gtk::Label::new(Some(&relative_time(item.ts, now_secs())));
    t_lbl.style_context().add_class("notif-time");

    let close_b = gtk::Button::with_label("✕");
    close_b.style_context().add_class("notif-close");
    let nid = item.id;
    close_b.connect_clicked(move |_| dismiss_cb(nid));

    top.pack_start(&app_lbl, true, true, 0);
    top.pack_start(&t_lbl, false, false, 0);
    top.pack_end(&close_b, false, false, 0);
    card.pack_start(&top, false, false, 0);

    let sum_lbl = gtk::Label::new(Some(&item.summary));
    sum_lbl.set_xalign(0.0);
    sum_lbl.style_context().add_class("notif-summary");
    sum_lbl.set_line_wrap(true);
    sum_lbl.set_max_width_chars(38);
    card.pack_start(&sum_lbl, false, false, 0);

    if !item.body.is_empty() {
        let body_lbl = gtk::Label::new(Some(&truncate(&item.body, 160)));
        body_lbl.set_xalign(0.0);
        body_lbl.style_context().add_class("notif-body");
        body_lbl.set_line_wrap(true);
        body_lbl.set_max_width_chars(40);
        card.pack_start(&body_lbl, false, false, 0);
    }
    card
}

fn rebuild_notification_list(app: &SharedApp) {
    let (list_box, items) = {
        let st = app.borrow();
        (st.notif_list_box.clone(), st.notifications.clone())
    };
    clear_box(&list_box);

    if items.is_empty() {
        let (empty, _) = make_icon_text_box("󰂚", "All caught up", "GeistMono Nerd Font 12", true, 0);
        empty.style_context().add_class("notif-empty");
        list_box.pack_start(&empty, false, false, 0);
    } else {
        for item in &items {
            let app_c = app.clone();
            let w = make_notif_widget(item, move |nid| dismiss_notification(&app_c, nid));
            list_box.pack_start(&w, false, false, 0);
        }
    }
    list_box.show_all();
    let is_notif = app.borrow().center_view == CenterView::Notifications;
    if is_notif {
        render_notifications_details(app);
    }
    app.borrow_mut().sync_center_geometry(true);
}

fn dismiss_notification(app: &SharedApp, nid: u64) {
    {
        let mut st = app.borrow_mut();
        st.notifications.retain(|n| n.id != nid);
        st.unread_count = st.unread_count.min(st.notifications.len());
        st.sync_badge();
    }
    rebuild_notification_list(app);
}

fn clear_all_notifications(app: &SharedApp) {
    {
        let mut st = app.borrow_mut();
        st.notifications.clear();
        st.unread_count = 0;
        st.sync_badge();
    }
    rebuild_notification_list(app);
}

fn show_toast(app: &SharedApp, item: NotificationItem) {
    let delay = if item.urgency >= 2 { 7500 } else { 5000 };
    {
        let mut st = app.borrow_mut();
        st.toast_items.insert(0, item);
        st.toast_items.truncate(3);
        let rm = overlay_right_margin(st.visible_dock_count(), st.dock_pill_w());
        ffi::layer_set_margin(&st.toast_win, Edge::Right, rm);
    }
    rebuild_toast_ui(app);
    app.borrow().toast_win.show_all();
    reset_toast_timer(app, delay);
}

fn rebuild_toast_ui(app: &SharedApp) {
    let (card, items) = {
        let st = app.borrow();
        (st.toast_card.clone(), st.toast_items.clone())
    };
    clear_box(&card);
    for item in &items {
        let ev = gtk::EventBox::new();
        ev.set_visible_window(false);
        ev.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
        let nid = item.id;
        let app_ev = app.clone();
        ev.connect_button_press_event(move |_, _| {
            dismiss_toast(&app_ev, nid);
            glib::Propagation::Stop
        });
        let app_btn = app.clone();
        ev.add(&make_notif_widget(item, move |id| dismiss_toast(&app_btn, id)));
        card.pack_start(&ev, false, false, 0);
    }
    card.show_all();
}

fn dismiss_toast(app: &SharedApp, nid: u64) {
    let empty = {
        let mut st = app.borrow_mut();
        st.toast_items.retain(|t| t.id != nid);
        if st.toast_items.is_empty() {
            st.hide_toast();
            true
        } else {
            false
        }
    };
    if !empty {
        rebuild_toast_ui(app);
    }
}

fn reset_toast_timer(app: &SharedApp, delay_ms: u64) {
    let mut st = app.borrow_mut();
    if let Some(id) = st.toast_timer.take() {
        id.remove();
    }
    let app_c = app.clone();
    let id = glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
        let mut s = app_c.borrow_mut();
        s.toast_timer = None;
        if !s.toast_hover {
            s.hide_toast();
        }
    });
    st.toast_timer = Some(id);
}

fn refresh_audio_async(app: &SharedApp) {
    let tx = app.borrow().tx.clone();
    thread::spawn(move || {
        let _ = tx.send(AppMsg::Audio(query_audio()));
    });
}

fn refresh_net_bt_power_async(app: &SharedApp) {
    let tx = app.borrow().tx.clone();
    thread::spawn(move || {
        let _ = tx.send(AppMsg::NetBtPower(query_net_bt_power()));
    });
}

fn start_audio_watcher(tx: glib::Sender<AppMsg>, running: Arc<AtomicBool>) {
    thread::spawn(move || {
        while running.load(Ordering::Relaxed) {
            if let Ok(mut child) = Command::new("stdbuf")
                .args(["-oL", "pactl", "subscribe"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(stdout) = child.stdout.take() {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        if !running.load(Ordering::Relaxed) {
                            break;
                        }
                        if line.contains("on sink")
                            || line.contains("on source")
                            || line.contains("on server")
                        {
                            let _ = tx.send(AppMsg::Audio(query_audio()));
                        }
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
            thread::sleep(Duration::from_secs(2));
        }
    });
}

fn start_media_watcher(tx: glib::Sender<AppMsg>, running: Arc<AtomicBool>) {
    thread::spawn(move || {
        let fmt = "{{playerName}}\x1f{{status}}\x1f{{title}}\x1f{{artist}}\x1f{{mpris:artUrl}}";
        while running.load(Ordering::Relaxed) {
            if let Ok(mut child) = Command::new("stdbuf")
                .args(["-oL", "playerctl", "--follow", "metadata", "--format", fmt])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(stdout) = child.stdout.take() {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        if !running.load(Ordering::Relaxed) {
                            break;
                        }
                        let parts: Vec<&str> = line.split('\x1f').collect();
                        let info = if parts.len() >= 5 {
                            MediaInfo {
                                player: parts[0].trim().into(),
                                status: parts[1].trim().into(),
                                title: parts[2].trim().into(),
                                artist: parts[3].trim().into(),
                                art: parts[4].trim().into(),
                            }
                        } else {
                            MediaInfo::default()
                        };
                        let _ = tx.send(AppMsg::Media(info));
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = tx.send(AppMsg::Media(MediaInfo::default()));
            thread::sleep(Duration::from_secs(2));
        }
    });
}

fn init_notification_monitor(tx: glib::Sender<AppMsg>) -> Option<gio::DBusConnection> {
    let addr = gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let mon = gio::DBusConnection::for_address_sync(
        addr.as_str(),
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )
    .ok()?;
    let rule = "type='method_call',interface='org.freedesktop.Notifications',member='Notify'";
    let params = (vec![rule], 0u32).to_variant();
    mon.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus.Monitoring",
        "BecomeMonitor",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
    )
    .ok()?;

    mon.add_filter(move |_conn, msg, incoming| {
        if incoming
            && msg.message_type() == gio::DBusMessageType::MethodCall
            && msg.interface().as_deref() == Some("org.freedesktop.Notifications")
            && msg.member().as_deref() == Some("Notify")
        {
            if let Some(body) = msg.body() {
                if body.n_children() >= 7 {
                    let app_name = body
                        .child_value(0)
                        .get::<String>()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "System".into());
                    let replaces_id = body.child_value(1).get::<u32>().unwrap_or(0);
                    let summary = strip_markup(&body.child_value(3).get::<String>().unwrap_or_default());
                    let text = strip_markup(&body.child_value(4).get::<String>().unwrap_or_default());
                    let mut urgency: u8 = 1;
                    let hints = body.child_value(6);
                    for i in 0..hints.n_children() {
                        let entry = hints.child_value(i);
                        if entry.n_children() >= 2
                            && entry.child_value(0).get::<String>().as_deref() == Some("urgency")
                        {
                            if let Some(v) = entry.child_value(1).get::<glib::Variant>() {
                                if let Some(u) = v.get::<u8>() {
                                    urgency = u;
                                } else if let Some(u) = v.get::<i32>() {
                                    urgency = u.clamp(0, 2) as u8;
                                }
                            }
                        }
                    }
                    if !summary.is_empty() || !text.is_empty() {
                        let _ = tx.send(AppMsg::Notification {
                            app_name,
                            replaces_id,
                            summary,
                            body: text,
                            urgency,
                        });
                    }
                }
            }
        }
        None
    });
    Some(mon)
}

fn init_brightness_dbus(app: &SharedApp) {
    let Ok(proxy) = gio::DBusProxy::for_bus_sync(
        gio::BusType::Session,
        gio::DBusProxyFlags::NONE,
        None,
        "com.system76.CosmicSettingsDaemon",
        "/com/system76/CosmicSettingsDaemon",
        "com.system76.CosmicSettingsDaemon",
        gio::Cancellable::NONE,
    ) else {
        return;
    };

    if let Some(max_v) = proxy
        .cached_property("MaxDisplayBrightness")
        .and_then(|v| v.get::<i32>())
    {
        app.borrow_mut().bri_max = max_v.max(1);
    }
    if let Some(cur_v) = proxy
        .cached_property("DisplayBrightness")
        .and_then(|v| v.get::<i32>())
    {
        app.borrow_mut().apply_bri_raw(cur_v);
    }

    let app_c = app.clone();
    proxy.connect_local("g-properties-changed", false, move |vals| {
        if let Some(changed) = vals.get(1).and_then(|v| v.get::<glib::Variant>().ok()) {
            for i in 0..changed.n_children() {
                let entry = changed.child_value(i);
                if entry.n_children() >= 2
                    && entry.child_value(0).get::<String>().as_deref() == Some("DisplayBrightness")
                {
                    if let Some(val) = entry
                        .child_value(1)
                        .get::<glib::Variant>()
                        .and_then(|v| v.get::<i32>())
                    {
                        app_c.borrow_mut().apply_bri_raw(val);
                    }
                }
            }
        }
        None
    });

    app.borrow_mut().bri_proxy = Some(proxy);
}

fn handle_ipc_cmd(app: &SharedApp, cmd: &str) -> String {
    match cmd {
        "ping" => "pong\n".into(),
        "toggle-bar" => {
            toggle_bar(app);
            "ok\n".into()
        }
        "show-bar" => {
            show_bar(app, false);
            "ok\n".into()
        }
        "stack-bar" | "edge-hit" => {
            stack_or_show_bar(app);
            "ok\n".into()
        }
        "hide-bar" => {
            close_center(app);
            close_overflow(app);
            hide_bar(app);
            "ok\n".into()
        }
        "toggle-overflow" | "show-overflow" => {
            toggle_overflow(app);
            "ok\n".into()
        }
        "toggle-center" => {
            toggle_center(app);
            "ok\n".into()
        }
        "show-center" => {
            open_center_view(app, CenterView::Main);
            "ok\n".into()
        }
        "show-notifications" | "notifications" => {
            open_center_view(app, CenterView::Notifications);
            "ok\n".into()
        }
        "show-wifi" => {
            open_center_view(app, CenterView::Wifi);
            "ok\n".into()
        }
        "show-bt" => {
            open_center_view(app, CenterView::Bluetooth);
            "ok\n".into()
        }
        "show-battery" => {
            open_center_view(app, CenterView::Battery);
            "ok\n".into()
        }
        "show-audio" => {
            open_center_view(app, CenterView::Audio);
            "ok\n".into()
        }
        "show-display" => {
            open_center_view(app, CenterView::Display);
            "ok\n".into()
        }
        "hide-center" => {
            close_center(app);
            "ok\n".into()
        }
        "pin" => {
            toggle_pin(app);
            format!("pinned={}\n", app.borrow().bar_pinned)
        }
        "reload-css" => {
            app.borrow().load_css();
            "ok\n".into()
        }
        "quit" => {
            let app_q = app.clone();
            glib::idle_add_local_once(move || {
                app_q.borrow_mut().cleanup();
                gtk::main_quit();
            });
            "bye\n".into()
        }
        _ => format!("unknown:{cmd}\n"),
    }
}

fn init_ipc_server(app: &SharedApp) {
    let path = sock_path();
    let _ = fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else {
        return;
    };
    let _ = listener.set_nonblocking(true);
    let fd = listener.as_raw_fd();
    app.borrow_mut()._ipc_listener = Some(listener);

    let app_c = app.clone();
    glib::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
        let stream = {
            let st = app_c.borrow();
            st._ipc_listener
                .as_ref()
                .and_then(|l| l.accept().ok())
                .map(|(s, _)| s)
        };
        if let Some(mut s) = stream {
            let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
            let mut buf = [0u8; 256];
            if let Ok(n) = s.read(&mut buf) {
                let cmd = String::from_utf8_lossy(&buf[..n]).trim().to_string();
                let resp = handle_ipc_cmd(&app_c, &cmd);
                let _ = s.write_all(resp.as_bytes());
            }
        }
        glib::ControlFlow::Continue
    });
}

fn build_dock_bar(slot: usize) -> DockBar {
    let bar_win = gtk::Window::new(gtk::WindowType::Toplevel);
    prep_rgba_window(&bar_win);
    ffi::layer_init(&bar_win);
    ffi::layer_set_namespace(&bar_win, "liquidbar");
    ffi::layer_set_layer(&bar_win, Layer::Overlay);
    ffi::layer_set_anchor(&bar_win, Edge::Right, true);
    ffi::layer_set_anchor(&bar_win, Edge::Top, true);
    ffi::layer_set_anchor(&bar_win, Edge::Bottom, true);
    ffi::layer_set_exclusive_zone(&bar_win, 0);
    ffi::layer_set_keyboard_mode(&bar_win, KeyboardMode::None);
    ffi::layer_set_margin(&bar_win, Edge::Top, 5);
    ffi::layer_set_margin(&bar_win, Edge::Bottom, 3);
    ffi::layer_set_margin(&bar_win, Edge::Right, stack_right_margin(slot, 62));
    bar_win.add_events(gdk::EventMask::ENTER_NOTIFY_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);

    let bar_pill = gtk::Box::new(gtk::Orientation::Vertical, 6);
    bar_pill.style_context().add_class("glass-dock");

    let (launcher_btn, _) = make_glyph_btn("󰣇", "GeistMono Nerd Font 17", 24);
    launcher_btn.style_context().add_class("dock-chip");
    launcher_btn.style_context().add_class("launcher-btn");
    launcher_btn.set_tooltip_text(Some("App Launcher"));
    launcher_btn.connect_clicked(|_| spawn_detached("cosmic-launcher", &[]));
    bar_pill.pack_start(&launcher_btn, false, false, 0);

    let (overview_btn, _) = make_glyph_btn("󰕮", "GeistMono Nerd Font 16", 24);
    overview_btn.style_context().add_class("dock-square");
    overview_btn.set_tooltip_text(Some("Workspaces & Windows Overview"));
    overview_btn.connect_clicked(|_| spawn_detached("cosmic-workspaces", &[]));
    bar_pill.pack_start(&overview_btn, false, false, 0);

    bar_pill.pack_start(&make_divider(), false, false, 0);

    let apps_wrap = gtk::Box::new(gtk::Orientation::Vertical, 3);
    let apps_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    apps_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    apps_scroll.set_propagate_natural_height(false);
    apps_scroll.set_min_content_height(44);
    let apps_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
    apps_scroll.add(&apps_box);

    let (overflow_btn, _) = make_glyph_btn("󰅃", "GeistMono Nerd Font 15", 22);
    overflow_btn.style_context().add_class("app-tile");
    overflow_btn.style_context().add_class("overflow-btn");
    overflow_btn.set_tooltip_text(Some("More apps"));
    overflow_btn.set_no_show_all(true);

    apps_wrap.pack_start(&apps_scroll, true, true, 0);
    apps_wrap.pack_end(&overflow_btn, false, false, 0);
    bar_pill.pack_start(&apps_wrap, true, true, 0);

    bar_pill.pack_start(&make_divider(), false, false, 0);

    let bottom_box = gtk::Box::new(gtk::Orientation::Vertical, 5);

    let bar_media_btn = gtk::Button::new();
    bar_media_btn.style_context().add_class("dock-chip");
    bar_media_btn.style_context().add_class("media-pill");
    let bar_media_icon = GlyphIcon::new("󰎈", "GeistMono Nerd Font 14", 20, 20, Some("media-icon"));
    bar_media_btn.add(bar_media_icon.widget());
    bar_media_btn.set_tooltip_text(Some("Click: Play/Pause • Right-click: Next"));
    bar_media_btn.set_no_show_all(true);
    bar_media_btn.connect_button_press_event(|_, ev| {
        if ev.button() == 3 {
            spawn_detached("playerctl", &["next"]);
            return glib::Propagation::Stop;
        }
        if ev.button() == 1 {
            spawn_detached("playerctl", &["play-pause"]);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    bottom_box.pack_start(&bar_media_btn, false, false, 0);

    let bar_vol_btn = gtk::Button::new();
    bar_vol_btn.style_context().add_class("dock-chip");
    bar_vol_btn.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
    let bar_vol_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let bar_vol_icon = GlyphIcon::new("󰕾", "GeistMono Nerd Font 13.5", 20, 18, Some("stat-icon"));
    let bar_vol_lbl = gtk::Label::new(Some("--%"));
    bar_vol_lbl.style_context().add_class("stat-val");
    bar_vol_box.pack_start(bar_vol_icon.widget(), false, false, 0);
    bar_vol_box.pack_start(&bar_vol_lbl, false, false, 0);
    bar_vol_btn.add(&bar_vol_box);
    bar_vol_btn.set_tooltip_text(Some("Click: Audio Details • Scroll: Volume • Middle: Mute"));
    bottom_box.pack_start(&bar_vol_btn, false, false, 0);

    let bar_bri_btn = gtk::Button::new();
    bar_bri_btn.style_context().add_class("dock-chip");
    bar_bri_btn.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
    let bar_bri_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let bri_icon = GlyphIcon::new("󰃟", "GeistMono Nerd Font 13.5", 20, 18, Some("stat-icon"));
    let bar_bri_lbl = gtk::Label::new(Some("--%"));
    bar_bri_lbl.style_context().add_class("stat-val");
    bar_bri_box.pack_start(bri_icon.widget(), false, false, 0);
    bar_bri_box.pack_start(&bar_bri_lbl, false, false, 0);
    bar_bri_btn.add(&bar_bri_box);
    bar_bri_btn.set_tooltip_text(Some("Click: Display Details • Scroll: Brightness"));
    bottom_box.pack_start(&bar_bri_btn, false, false, 0);

    let net_split = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    net_split.style_context().add_class("net-split-box");
    net_split.set_homogeneous(true);
    let dock_wifi_btn = gtk::Button::new();
    dock_wifi_btn.style_context().add_class("mini-half");
    let bar_wifi_icon = GlyphIcon::new("󰤨", "GeistMono Nerd Font 13.5", 18, 18, Some("stat-icon"));
    dock_wifi_btn.add(bar_wifi_icon.widget());
    dock_wifi_btn.set_tooltip_text(Some("Click: Wi-Fi & Network Details"));
    let dock_bt_btn = gtk::Button::new();
    dock_bt_btn.style_context().add_class("mini-half");
    let bar_bt_icon = GlyphIcon::new("󰂯", "GeistMono Nerd Font 13.5", 18, 18, Some("stat-icon"));
    dock_bt_btn.add(bar_bt_icon.widget());
    dock_bt_btn.set_tooltip_text(Some("Click: Bluetooth Devices & Battery"));
    net_split.pack_start(&dock_wifi_btn, true, true, 0);
    net_split.pack_start(&dock_bt_btn, true, true, 0);
    bottom_box.pack_start(&net_split, false, false, 0);

    let bar_bat_btn = gtk::Button::new();
    bar_bat_btn.style_context().add_class("dock-chip");
    let bar_bat_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let bar_bat_icon = GlyphIcon::new("󰁹", "GeistMono Nerd Font 13.5", 20, 18, Some("stat-icon"));
    let bar_bat_lbl = gtk::Label::new(Some("--%"));
    bar_bat_lbl.style_context().add_class("stat-val");
    bar_bat_box.pack_start(bar_bat_icon.widget(), false, false, 0);
    bar_bat_box.pack_start(&bar_bat_lbl, false, false, 0);
    bar_bat_btn.add(&bar_bat_box);
    bar_bat_btn.set_tooltip_text(Some("Click: Battery Health, Wattage & Power"));
    bottom_box.pack_start(&bar_bat_btn, false, false, 0);

    let clock_btn = gtk::Button::new();
    clock_btn.style_context().add_class("dock-chip");
    clock_btn.style_context().add_class("clock-btn");
    let clock_inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let bar_hour_lbl = gtk::Label::new(Some("00"));
    bar_hour_lbl.style_context().add_class("clock-hour");
    let bar_min_lbl = gtk::Label::new(Some("00"));
    bar_min_lbl.style_context().add_class("clock-min");
    clock_inner.pack_start(&bar_hour_lbl, false, false, 0);
    clock_inner.pack_start(&bar_min_lbl, false, false, 0);
    clock_btn.add(&clock_inner);
    clock_btn.set_tooltip_text(Some("Control & Notification Center"));
    bottom_box.pack_start(&clock_btn, false, false, 0);

    let notif_btn = gtk::Button::new();
    notif_btn.style_context().add_class("dock-chip");
    notif_btn.style_context().add_class("notif-trigger");
    let c_inner = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    c_inner.set_halign(gtk::Align::Center);
    let bar_bell_icon = GlyphIcon::new("󰂚", "GeistMono Nerd Font 13.5", 18, 18, Some("stat-icon"));
    let bar_notif_badge = gtk::Label::new(Some(""));
    bar_notif_badge.style_context().add_class("notif-badge");
    bar_notif_badge.set_no_show_all(true);
    c_inner.pack_start(bar_bell_icon.widget(), false, false, 0);
    c_inner.pack_start(&bar_notif_badge, false, false, 0);
    notif_btn.add(&c_inner);
    notif_btn.set_tooltip_text(Some("Notifications Overview"));
    bottom_box.pack_start(&notif_btn, false, false, 0);

    let (center_btn, _) = make_glyph_btn("󰕰", "GeistMono Nerd Font 16", 24);
    center_btn.style_context().add_class("dock-square");
    center_btn.style_context().add_class("center-overview-btn");
    center_btn.set_tooltip_text(Some("Control Center Overview (Wi-Fi, Caffeine, Notifications)"));
    bottom_box.pack_start(&center_btn, false, false, 0);

    bar_pill.pack_end(&bottom_box, false, false, 0);

    let dock_layout = gtk::Layout::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    dock_layout.put(&bar_pill, 26, 0);
    bar_win.add(&dock_layout);

    DockBar {
        slot,
        bar_win,
        bar_pill,
        dock_layout,
        launcher_btn,
        overview_btn,
        bottom_box,
        apps_box,
        dock_apps: Vec::new(),
        overflow_btn,
        bar_media_btn,
        bar_media_icon,
        bar_vol_btn,
        bar_vol_icon,
        bar_vol_lbl,
        bar_bri_btn,
        bar_bri_lbl,
        dock_wifi_btn,
        bar_wifi_icon,
        dock_bt_btn,
        bar_bt_icon,
        bar_bat_btn,
        bar_bat_icon,
        bar_bat_lbl,
        clock_btn,
        bar_hour_lbl,
        bar_min_lbl,
        notif_btn,
        center_btn,
        bar_bell_icon,
        bar_notif_badge,
        visible: false,
        hovering: false,
        anim: SlideAnim::new(96.0),
        x_shown: 26.0,
        x_hidden: 96.0,
        size: (0, 0),
        pill_w: 62,
    }
}

fn wire_dock_bar(app: &SharedApp, dock: &DockBar) {
    let wid = dock.wid();

    let a = app.clone();
    dock.bar_win.connect_realize(move |_| {
        if let Ok(st) = a.try_borrow() {
            if let Some(d) = st.docks.iter().find(|d| d.wid() == wid) {
                d.sync_input_region();
            }
        }
    });

    let a = app.clone();
    dock.bar_win.connect_enter_notify_event(move |_, _| {
        let need_reopen = {
            let mut st = a.borrow_mut();
            st.hide_seq = st.hide_seq.wrapping_add(1);
            if let Some(id) = st.hide_timer.take() {
                id.remove();
            }
            if let Some(id) = st.fallback_hide_timer.take() {
                id.remove();
            }
            if let Some(d) = st.docks.iter_mut().find(|d| d.wid() == wid) {
                d.hovering = true;
            }
            st.docks
                .iter()
                .any(|d| d.visible && (d.anim.pos - d.x_shown).abs() > 2.0)
        };
        if need_reopen {
            show_bar(&a, false);
        }
        glib::Propagation::Proceed
    });

    let a = app.clone();
    dock.bar_win.connect_leave_notify_event(move |_, ev| {
        if ev.detail() == gdk::NotifyType::Inferior || ev.mode() != gdk::CrossingMode::Normal {
            return glib::Propagation::Proceed;
        }
        let still_on = {
            let mut st = a.borrow_mut();
            if let Some(d) = st.docks.iter_mut().find(|d| d.wid() == wid) {
                d.hovering = false;
            }
            st.pointer_on_any_bar()
        };
        if !still_on {
            schedule_hide(&a, 450);
        }
        glib::Propagation::Proceed
    });

    let a = app.clone();
    dock.overflow_btn.connect_clicked(move |_| toggle_overflow(&a));

    dock.bar_vol_btn.connect_scroll_event(move |_, ev| {
        let delta = match ev.direction() {
            gdk::ScrollDirection::Up => Some("5%+"),
            gdk::ScrollDirection::Down => Some("5%-"),
            gdk::ScrollDirection::Smooth => {
                let dy = ev.delta().1;
                if dy.abs() > 0.1 {
                    Some(if dy > 0.0 { "5%-" } else { "5%+" })
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(d) = delta {
            spawn_detached("wpctl", &["set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", d]);
        }
        glib::Propagation::Stop
    });
    dock.bar_vol_btn.connect_button_press_event(move |_, ev| {
        if ev.button() == 2 {
            spawn_detached("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    let a = app.clone();
    dock.bar_vol_btn
        .connect_clicked(move |_| open_center_view(&a, CenterView::Audio));

    let a = app.clone();
    dock.bar_bri_btn.connect_scroll_event(move |_, ev| {
        let delta = match ev.direction() {
            gdk::ScrollDirection::Up => 5,
            gdk::ScrollDirection::Down => -5,
            gdk::ScrollDirection::Smooth => {
                let dy = ev.delta().1;
                if dy.abs() > 0.1 {
                    if dy > 0.0 { -5 } else { 5 }
                } else {
                    0
                }
            }
            _ => 0,
        };
        if delta != 0 {
            let st = a.borrow();
            st.set_brightness_pct(st.bri_pct + delta);
        }
        glib::Propagation::Stop
    });
    let a = app.clone();
    dock.bar_bri_btn
        .connect_clicked(move |_| open_center_view(&a, CenterView::Display));

    let a = app.clone();
    dock.dock_wifi_btn
        .connect_clicked(move |_| open_center_view(&a, CenterView::Wifi));
    let a = app.clone();
    dock.dock_bt_btn
        .connect_clicked(move |_| open_center_view(&a, CenterView::Bluetooth));
    let a = app.clone();
    dock.bar_bat_btn
        .connect_clicked(move |_| open_center_view(&a, CenterView::Battery));
    let a = app.clone();
    dock.clock_btn
        .connect_clicked(move |_| open_center_view_ex(&a, CenterView::Main, true));
    let a = app.clone();
    dock.notif_btn
        .connect_clicked(move |_| open_center_view(&a, CenterView::Notifications));
    let a = app.clone();
    dock.center_btn
        .connect_clicked(move |_| open_center_view(&a, CenterView::Main));

    let a = app.clone();
    dock.bar_pill.connect_size_allocate(move |_, _| {
        let a2 = a.clone();
        glib::idle_add_local_once(move || {
            let cap_changed = {
                let mut st = a2.borrow_mut();
                let mut cap = st.dock_apps_cap;
                let ch = st
                    .docks
                    .iter_mut()
                    .find(|d| d.wid() == wid)
                    .map(|d| d.sync_geometry(&mut cap))
                    .unwrap_or(false);
                st.dock_apps_cap = cap;
                st.sync_overlay_margins();
                ch
            };
            if cap_changed {
                rebuild_apps_dock(&a2);
            }
        });
    });

    attach_sliding_blur(app, &dock.bar_win, dock.bar_pill.upcast_ref(), 0, 24, true);
}

fn acquire_instance_lock() -> Option<fs::File> {
    let lock_path = sock_path().with_extension("lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok()?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return None;
    }
    Some(file)
}

fn build_and_run() -> i32 {
    if send_ipc("ping").as_deref() == Some("pong") {
        eprintln!("liquidbar is already running.");
        return 0;
    }
    let Some(_instance_lock) = acquire_instance_lock() else {
        eprintln!("liquidbar is already running.");
        return 0;
    };
    if gtk::init().is_err() {
        eprintln!("failed to initialize GTK");
        return 1;
    }

    let bridge = WaylandBridge::init();
    let apps = AppRegistry::new();
    let favorites = apps.load_favorites();
    let css_provider = gtk::CssProvider::new();
    #[allow(deprecated)]
    let (tx, rx) = glib::MainContext::channel::<AppMsg>(glib::Priority::DEFAULT);
    let running = Arc::new(AtomicBool::new(true));

    // --- Window 1: Right-edge hover trigger ---
    let trigger_win = gtk::Window::new(gtk::WindowType::Toplevel);
    prep_rgba_window(&trigger_win);
    ffi::layer_init(&trigger_win);
    ffi::layer_set_namespace(&trigger_win, "liquidbar-trigger");
    ffi::layer_set_layer(&trigger_win, Layer::Overlay);
    ffi::layer_set_anchor(&trigger_win, Edge::Right, true);
    ffi::layer_set_anchor(&trigger_win, Edge::Top, true);
    ffi::layer_set_anchor(&trigger_win, Edge::Bottom, true);
    ffi::layer_set_exclusive_zone(&trigger_win, 0);
    ffi::layer_set_keyboard_mode(&trigger_win, KeyboardMode::None);
    let trigger_strip = gtk::DrawingArea::new();
    trigger_strip.set_size_request(5, -1);
    trigger_strip.connect_draw(|w, cr| {
        let a = w.allocation();
        let (wf, hf) = (a.width() as f64, a.height() as f64);
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.005);
        let _ = cr.paint();
        let (pw, ph) = (2.0, 74.0);
        let px = wf - pw - 1.0;
        let py = (hf - ph) / 2.0;
        let r = pw / 2.0;
        cr.set_operator(cairo::Operator::Over);
        cr.new_sub_path();
        cr.arc(px + r, py + r, r, PI, 2.0 * PI);
        cr.arc(px + r, py + ph - r, r, 0.0, PI);
        cr.close_path();
        cr.set_source_rgba(0.86, 0.94, 1.0, 0.28);
        let _ = cr.fill();
        glib::Propagation::Stop
    });
    trigger_win.add_events(
        gdk::EventMask::ENTER_NOTIFY_MASK
            | gdk::EventMask::LEAVE_NOTIFY_MASK
            | gdk::EventMask::POINTER_MOTION_MASK,
    );
    trigger_win.add(&trigger_strip);
    trigger_win.set_default_size(5, 900);

    // --- Window 2: Click-outside backdrop ---
    let backdrop_win = gtk::Window::new(gtk::WindowType::Toplevel);
    prep_rgba_window(&backdrop_win);
    ffi::layer_init(&backdrop_win);
    ffi::layer_set_namespace(&backdrop_win, "liquidbar-backdrop");
    ffi::layer_set_layer(&backdrop_win, Layer::Top);
    for e in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        ffi::layer_set_anchor(&backdrop_win, e, true);
    }
    ffi::layer_set_exclusive_zone(&backdrop_win, -1);
    ffi::layer_set_keyboard_mode(&backdrop_win, KeyboardMode::None);
    let backdrop_ev = gtk::EventBox::new();
    backdrop_ev.set_visible_window(false);
    backdrop_ev.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
    backdrop_win.add(&backdrop_ev);

    let first_dock = build_dock_bar(0);

    // --- Window 4: Control & Notification Center + Detail Inspectors ---
    let center_win = gtk::Window::new(gtk::WindowType::Toplevel);
    prep_rgba_window(&center_win);
    ffi::layer_init(&center_win);
    ffi::layer_set_namespace(&center_win, "liquidbar-center");
    ffi::layer_set_layer(&center_win, Layer::Overlay);
    ffi::layer_set_anchor(&center_win, Edge::Right, true);
    ffi::layer_set_anchor(&center_win, Edge::Bottom, true);
    ffi::layer_set_margin(&center_win, Edge::Right, 78);
    ffi::layer_set_margin(&center_win, Edge::Bottom, 8);
    ffi::layer_set_exclusive_zone(&center_win, 0);
    ffi::layer_set_keyboard_mode(&center_win, KeyboardMode::OnDemand);

    let center_panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    center_panel.style_context().add_class("glass-center");
    center_panel.set_size_request(392, -1);

    let center_stack = gtk::Stack::new();
    center_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    center_stack.set_transition_duration(120);
    center_stack.set_vhomogeneous(false);
    center_stack.set_hhomogeneous(true);

    // Page 1: Main Control & Notification Center
    let main_page = gtk::Box::new(gtk::Orientation::Vertical, 11);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let h_left = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let center_time_lbl = gtk::Label::new(Some("00:00"));
    center_time_lbl.set_xalign(0.0);
    center_time_lbl.style_context().add_class("center-time");
    let center_date_lbl = gtk::Label::new(Some(""));
    center_date_lbl.set_xalign(0.0);
    center_date_lbl.style_context().add_class("center-date");
    h_left.pack_start(&center_time_lbl, false, false, 0);
    h_left.pack_start(&center_date_lbl, false, false, 0);
    header.pack_start(&h_left, true, true, 0);

    let h_right = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    h_right.set_valign(gtk::Align::Center);
    let (pin_btn, _) = make_glyph_btn("󰐃", "GeistMono Nerd Font 14", 20);
    pin_btn.style_context().add_class("icon-circle");
    pin_btn.set_tooltip_text(Some("Pin dock open (disable auto-hide)"));
    let (settings_btn, _) = make_glyph_btn("󰒓", "GeistMono Nerd Font 14", 20);
    settings_btn.style_context().add_class("icon-circle");
    settings_btn.set_tooltip_text(Some("COSMIC Settings"));
    let (power_toggle_btn, _) = make_glyph_btn("󰐥", "GeistMono Nerd Font 14", 20);
    power_toggle_btn.style_context().add_class("icon-circle");
    power_toggle_btn.style_context().add_class("danger");
    power_toggle_btn.set_tooltip_text(Some("Power actions"));
    h_right.pack_start(&pin_btn, false, false, 0);
    h_right.pack_start(&settings_btn, false, false, 0);
    h_right.pack_start(&power_toggle_btn, false, false, 0);
    header.pack_end(&h_right, false, false, 0);
    main_page.pack_start(&header, false, false, 0);

    let power_strip = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    power_strip.style_context().add_class("power-strip");
    power_strip.set_homogeneous(true);
    power_strip.set_no_show_all(true);
    main_page.pack_start(&power_strip, false, false, 0);

    let qs_grid = gtk::Grid::new();
    qs_grid.set_column_spacing(8);
    qs_grid.set_row_spacing(8);
    qs_grid.set_column_homogeneous(true);
    main_page.pack_start(&qs_grid, false, false, 0);

    let sliders_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    sliders_card.style_context().add_class("glass-card");

    let vol_row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    let (vol_mute_btn, vol_mute_icon) = make_glyph_btn("󰕾", "GeistMono Nerd Font 14", 20);
    vol_mute_btn.style_context().add_class("slider-icon-btn");
    vol_mute_btn.set_tooltip_text(Some("Mute / Unmute Output"));
    vol_mute_btn.connect_clicked(|_| {
        spawn_detached("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"])
    });
    let vol_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
    vol_scale.set_draw_value(false);
    vol_scale.style_context().add_class("glass-scale");
    let vol_pct_lbl = gtk::Label::new(Some("0%"));
    vol_pct_lbl.set_xalign(1.0);
    vol_pct_lbl.style_context().add_class("slider-pct");
    let (sink_expand_btn, sink_expand_icon) = make_glyph_btn("󰍝", "GeistMono Nerd Font 14", 20);
    sink_expand_btn.style_context().add_class("slider-icon-btn");
    sink_expand_btn.set_tooltip_text(Some("Switch audio output"));
    let audio_detail_btn = gtk::Button::with_label("›");
    audio_detail_btn.style_context().add_class("slider-icon-btn");
    audio_detail_btn.set_tooltip_text(Some("Open Audio & Streams Inspector"));
    vol_row.pack_start(&vol_mute_btn, false, false, 0);
    vol_row.pack_start(&vol_scale, true, true, 0);
    vol_row.pack_start(&vol_pct_lbl, false, false, 0);
    vol_row.pack_start(&sink_expand_btn, false, false, 0);
    vol_row.pack_start(&audio_detail_btn, false, false, 0);
    sliders_card.pack_start(&vol_row, false, false, 0);

    let sink_list_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    sink_list_box.set_no_show_all(true);
    sliders_card.pack_start(&sink_list_box, false, false, 0);

    let mic_row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    let (mic_mute_btn, mic_mute_icon) = make_glyph_btn("󰍬", "GeistMono Nerd Font 14", 20);
    mic_mute_btn.style_context().add_class("slider-icon-btn");
    mic_mute_btn.set_tooltip_text(Some("Mute / Unmute Microphone"));
    mic_mute_btn.connect_clicked(|_| {
        spawn_detached("wpctl", &["set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"])
    });
    let mic_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
    mic_scale.set_draw_value(false);
    mic_scale.style_context().add_class("glass-scale");
    let mic_pct_lbl = gtk::Label::new(Some("0%"));
    mic_pct_lbl.set_xalign(1.0);
    mic_pct_lbl.style_context().add_class("slider-pct");
    mic_row.pack_start(&mic_mute_btn, false, false, 0);
    mic_row.pack_start(&mic_scale, true, true, 0);
    mic_row.pack_start(&mic_pct_lbl, false, false, 0);
    sliders_card.pack_start(&mic_row, false, false, 0);

    let bri_row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    let (bri_btn, _) = make_glyph_btn("󰃟", "GeistMono Nerd Font 14", 20);
    bri_btn.style_context().add_class("slider-icon-btn");
    bri_btn.set_can_focus(false);
    let bri_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 5.0, 100.0, 1.0);
    bri_scale.set_draw_value(false);
    bri_scale.style_context().add_class("glass-scale");
    bri_scale.style_context().add_class("brightness");
    let bri_pct_lbl = gtk::Label::new(Some("75%"));
    bri_pct_lbl.set_xalign(1.0);
    bri_pct_lbl.style_context().add_class("slider-pct");
    let bri_detail_btn = gtk::Button::with_label("›");
    bri_detail_btn.style_context().add_class("slider-icon-btn");
    bri_detail_btn.set_tooltip_text(Some("Open Display & Brightness Inspector"));
    bri_row.pack_start(&bri_btn, false, false, 0);
    bri_row.pack_start(&bri_scale, true, true, 0);
    bri_row.pack_start(&bri_pct_lbl, false, false, 0);
    bri_row.pack_start(&bri_detail_btn, false, false, 0);
    sliders_card.pack_start(&bri_row, false, false, 0);
    main_page.pack_start(&sliders_card, false, false, 0);

    let media_card = gtk::Box::new(gtk::Orientation::Horizontal, 11);
    media_card.style_context().add_class("glass-card");
    let media_art = RoundedArt::new(54, 12.0);
    media_card.pack_start(&media_art.area, false, false, 0);
    let m_info = gtk::Box::new(gtk::Orientation::Vertical, 2);
    m_info.set_valign(gtk::Align::Center);
    let media_player_lbl = gtk::Label::new(Some(""));
    media_player_lbl.set_xalign(0.0);
    media_player_lbl.style_context().add_class("media-card-player");
    let media_title_lbl = gtk::Label::new(Some(""));
    media_title_lbl.set_xalign(0.0);
    media_title_lbl.style_context().add_class("media-card-title");
    media_title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    media_title_lbl.set_max_width_chars(20);
    let media_artist_lbl = gtk::Label::new(Some(""));
    media_artist_lbl.set_xalign(0.0);
    media_artist_lbl.style_context().add_class("media-card-artist");
    media_artist_lbl.set_ellipsize(pango::EllipsizeMode::End);
    media_artist_lbl.set_max_width_chars(22);
    m_info.pack_start(&media_player_lbl, false, false, 0);
    m_info.pack_start(&media_title_lbl, false, false, 0);
    m_info.pack_start(&media_artist_lbl, false, false, 0);
    media_card.pack_start(&m_info, true, true, 0);

    let m_ctrls = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    m_ctrls.set_valign(gtk::Align::Center);
    let (prev_btn, _) = make_glyph_btn("󰒮", "GeistMono Nerd Font 13", 18);
    prev_btn.style_context().add_class("media-ctrl");
    prev_btn.connect_clicked(|_| spawn_detached("playerctl", &["previous"]));
    let (media_play_btn, media_play_icon) = make_glyph_btn("󰐊", "GeistMono Nerd Font 13", 20);
    media_play_btn.style_context().add_class("media-ctrl");
    media_play_btn.style_context().add_class("play-btn");
    media_play_btn.connect_clicked(|_| spawn_detached("playerctl", &["play-pause"]));
    let (next_btn, _) = make_glyph_btn("󰒭", "GeistMono Nerd Font 13", 18);
    next_btn.style_context().add_class("media-ctrl");
    next_btn.connect_clicked(|_| spawn_detached("playerctl", &["next"]));
    m_ctrls.pack_start(&prev_btn, false, false, 0);
    m_ctrls.pack_start(&media_play_btn, false, false, 0);
    m_ctrls.pack_start(&next_btn, false, false, 0);
    media_card.pack_end(&m_ctrls, false, false, 0);
    media_card.set_no_show_all(true);
    main_page.pack_start(&media_card, false, false, 0);

    let notif_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    notif_card.style_context().add_class("glass-card");
    let n_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let notif_title_lbl = gtk::Label::new(Some("Notifications"));
    notif_title_lbl.set_xalign(0.0);
    notif_title_lbl.style_context().add_class("section-title");
    let clear_btn = gtk::Button::with_label("Clear all");
    clear_btn.style_context().add_class("clear-btn");
    n_hdr.pack_start(&notif_title_lbl, true, true, 0);
    n_hdr.pack_end(&clear_btn, false, false, 0);
    notif_card.pack_start(&n_hdr, false, false, 0);

    let notif_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    notif_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    notif_scroll.set_propagate_natural_height(true);
    notif_scroll.set_max_content_height(240);
    let notif_list_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    notif_scroll.add(&notif_list_box);
    notif_card.pack_start(&notif_scroll, true, true, 0);
    main_page.pack_start(&notif_card, true, true, 0);

    // Page 2: Detail Inspector view (Back button + title + scrollable rich details)
    let detail_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let detail_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let back_btn = gtk::Button::with_label("‹");
    back_btn.style_context().add_class("icon-circle");
    back_btn.set_tooltip_text(Some("Back to Control Center"));
    back_btn.set_no_show_all(true);
    let detail_title_lbl = gtk::Label::new(Some("Details"));
    detail_title_lbl.set_xalign(0.0);
    detail_title_lbl.style_context().add_class("inspector-title");
    let detail_actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    detail_hdr.pack_start(&back_btn, false, false, 0);
    detail_hdr.pack_start(&detail_title_lbl, true, true, 0);
    detail_hdr.pack_end(&detail_actions_box, false, false, 0);
    detail_page.pack_start(&detail_hdr, false, false, 0);

    let detail_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    detail_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    detail_scroll.set_propagate_natural_height(true);
    detail_scroll.set_min_content_height(260);
    detail_scroll.set_max_content_height(520);
    let detail_box = gtk::Box::new(gtk::Orientation::Vertical, 9);
    detail_scroll.add(&detail_box);
    detail_page.pack_start(&detail_scroll, true, true, 0);

    center_stack.add_named(&main_page, "main");
    center_stack.add_named(&detail_page, "detail");
    main_page.show_all();
    detail_page.show_all();
    center_panel.pack_start(&center_stack, true, true, 0);

    let center_layout = gtk::Layout::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    center_layout.put(&center_panel, 26, 18);
    center_win.add(&center_layout);

    // --- Window 5: Floating Liquid-Glass Toasts ---
    let toast_win = gtk::Window::new(gtk::WindowType::Toplevel);
    prep_rgba_window(&toast_win);
    ffi::layer_init(&toast_win);
    ffi::layer_set_namespace(&toast_win, "liquidbar-toast");
    ffi::layer_set_layer(&toast_win, Layer::Overlay);
    ffi::layer_set_anchor(&toast_win, Edge::Top, true);
    ffi::layer_set_anchor(&toast_win, Edge::Right, true);
    ffi::layer_set_margin(&toast_win, Edge::Top, 14);
    ffi::layer_set_margin(&toast_win, Edge::Right, 4);
    ffi::layer_set_exclusive_zone(&toast_win, 0);
    ffi::layer_set_keyboard_mode(&toast_win, KeyboardMode::None);
    toast_win.add_events(
        gdk::EventMask::ENTER_NOTIFY_MASK
            | gdk::EventMask::LEAVE_NOTIFY_MASK
            | gdk::EventMask::BUTTON_PRESS_MASK,
    );
    let toast_outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    toast_outer.style_context().add_class("toast-outer");
    let toast_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    toast_card.style_context().add_class("glass-toast");
    toast_card.set_size_request(320, -1);
    toast_outer.pack_start(&toast_card, true, true, 0);
    toast_win.add(&toast_outer);

    // --- Window 6: Floating Liquid-Glass Overflow Apps Popup ---
    let overflow_win = gtk::Window::new(gtk::WindowType::Toplevel);
    prep_rgba_window(&overflow_win);
    ffi::layer_init(&overflow_win);
    ffi::layer_set_namespace(&overflow_win, "liquidbar-overflow");
    ffi::layer_set_layer(&overflow_win, Layer::Overlay);
    ffi::layer_set_anchor(&overflow_win, Edge::Right, true);
    ffi::layer_set_anchor(&overflow_win, Edge::Bottom, true);
    ffi::layer_set_margin(&overflow_win, Edge::Right, 78);
    ffi::layer_set_margin(&overflow_win, Edge::Bottom, 260);
    ffi::layer_set_exclusive_zone(&overflow_win, 0);
    ffi::layer_set_keyboard_mode(&overflow_win, KeyboardMode::OnDemand);

    let overflow_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    overflow_card.style_context().add_class("glass-center");
    overflow_card.set_size_request(248, -1);
    let ov_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let overflow_title_lbl = gtk::Label::new(Some("More Apps"));
    overflow_title_lbl.set_xalign(0.0);
    overflow_title_lbl.style_context().add_class("section-title");
    let overflow_close_btn = gtk::Button::with_label("✕");
    overflow_close_btn.style_context().add_class("notif-close");
    ov_hdr.pack_start(&overflow_title_lbl, true, true, 0);
    ov_hdr.pack_end(&overflow_close_btn, false, false, 0);
    overflow_card.pack_start(&ov_hdr, false, false, 0);

    let overflow_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    overflow_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    overflow_scroll.set_propagate_natural_height(true);
    overflow_scroll.set_max_content_height(380);
    let overflow_list_box = gtk::Box::new(gtk::Orientation::Vertical, 5);
    overflow_scroll.add(&overflow_list_box);
    overflow_card.pack_start(&overflow_scroll, true, true, 0);
    overflow_win.add(&overflow_card);

    let placeholder_tile = |icon: &str, sub: &str| QuickTile {
        shell: gtk::Box::new(gtk::Orientation::Horizontal, 0),
        icon: GlyphIcon::new(icon, "GeistMono Nerd Font 16", 22, 22, Some("qs-icon")),
        sub: gtk::Label::new(Some(sub)),
    };

    let app: SharedApp = Rc::new(RefCell::new(AppState {
        bridge,
        apps,
        favorites,
        css_provider,
        tx: tx.clone(),
        running: running.clone(),
        _css_mon: None,
        _fav_mon: None,
        _dbus_mon: None,
        bri_proxy: None,
        _ipc_listener: None,
        trigger_win: trigger_win.clone(),
        backdrop_win: backdrop_win.clone(),
        docks: vec![first_dock],
        center_win: center_win.clone(),
        center_panel: center_panel.clone(),
        center_layout: center_layout.clone(),
        center_stack: center_stack.clone(),
        detail_scroll,
        detail_box,
        detail_title_lbl,
        detail_actions_box,
        overflow_win: overflow_win.clone(),
        overflow_list_box,
        overflow_title_lbl,
        toast_win: toast_win.clone(),
        toast_card: toast_card.clone(),
        overflow_apps: Vec::new(),
        dock_apps_cap: 16,
        back_btn: back_btn.clone(),
        center_time_lbl,
        center_date_lbl,
        pin_btn: pin_btn.clone(),
        power_strip: power_strip.clone(),
        qs_wifi: placeholder_tile("󰤨", "Checking…"),
        qs_bt: placeholder_tile("󰂯", "Checking…"),
        qs_dnd: placeholder_tile("󰂛", "Alerts On"),
        qs_power: placeholder_tile("󰓅", "Balanced"),
        qs_caffeine: placeholder_tile("󰅶", "Off"),
        vol_mute_btn,
        vol_mute_icon,
        vol_scale: vol_scale.clone(),
        vol_pct_lbl,
        sink_expand_icon,
        sink_list_box: sink_list_box.clone(),
        mic_mute_btn,
        mic_mute_icon,
        mic_scale: mic_scale.clone(),
        mic_pct_lbl,
        bri_scale: bri_scale.clone(),
        bri_pct_lbl,
        media_card,
        media_art,
        media_player_lbl,
        media_title_lbl,
        media_artist_lbl,
        media_play_icon,
        notif_title_lbl,
        notif_scroll,
        notif_list_box,
        bar_pinned: false,
        hide_seq: 0,
        center_open: false,
        overflow_open: false,
        center_view: CenterView::Main,
        clock_trigger: false,
        power_menu_open: false,
        sink_menu_open: false,
        dnd: false,
        caffeine_proc: None,
        app_cycle_idx: HashMap::new(),
        hide_timer: None,
        fallback_hide_timer: None,
        vol_debounce: None,
        mic_debounce: None,
        bri_debounce: None,
        updating_sliders: Rc::new(Cell::new(false)),
        center_anim: SlideAnim::new(440.0),
        center_x_shown: 26.0,
        center_x_hidden: 440.0,
        center_size: (0, 0),
        sinks: Vec::new(),
        default_sink: String::new(),
        bri_pct: 75,
        bri_max: 400000,
        wifi_on: false,
        bt_on: false,
        power_profile: "balanced".into(),
        notif_dnd_btn: None,
        last_btn_anim_ts: 0.0,
        media: MediaInfo::default(),
        last_audio: None,
        last_net: None,
        last_net_sample: None,
        notifications: Vec::new(),
        unread_count: 0,
        next_nid: 1,
        toast_items: Vec::new(),
        toast_hover: false,
        toast_timer: None,
        blur_cache: HashMap::new(),
    }));

    // Build Quick Settings tiles + Power strip wired to `app`
    {
        for (ico, lbl, prog, args, danger) in [
            ("󰌾", "Lock", "loginctl", vec!["lock-session"], false),
            ("󰤄", "Sleep", "systemctl", vec!["suspend"], false),
            ("󰍃", "Logout", "cosmic-osd", vec!["log-out"], false),
            ("󰐥", "Power", "cosmic-osd", vec!["shutdown"], true),
        ] {
            let b = make_icon_pill_btn(ico, lbl);
            b.style_context().add_class("power-btn");
            if danger {
                b.style_context().add_class("danger");
            }
            let app_c = app.clone();
            b.connect_clicked(move |_| {
                close_center(&app_c);
                let arg_refs: Vec<&str> = args.iter().copied().collect();
                spawn_detached(prog, &arg_refs);
            });
            power_strip.pack_start(&b, true, true, 0);
        }

        let app_wl = app.clone();
        let app_wi = app.clone();
        let qs_wifi = make_qs_tile(
            "󰤨",
            "Wi-Fi",
            "Checking…",
            false,
            move || {
                let target = {
                    let st = app_wl.borrow();
                    let next = !st.wifi_on;
                    set_class(&st.qs_wifi.shell, "active", next);
                    st.qs_wifi.sub.set_text("Toggling…");
                    if st.wifi_on { "off" } else { "on" }
                };
                spawn_detached("nmcli", &["radio", "wifi", target]);
                let app_r = app_wl.clone();
                glib::timeout_add_local_once(Duration::from_millis(700), move || {
                    refresh_net_bt_power_async(&app_r);
                });
            },
            Some(move || switch_center_view(&app_wi, CenterView::Wifi)),
        );

        let app_bl = app.clone();
        let app_bi = app.clone();
        let qs_bt = make_qs_tile(
            "󰂯",
            "Bluetooth",
            "Checking…",
            false,
            move || {
                let target = {
                    let st = app_bl.borrow();
                    let next = !st.bt_on;
                    set_class(&st.qs_bt.shell, "active", next);
                    st.qs_bt.sub.set_text("Toggling…");
                    if st.bt_on { "off" } else { "on" }
                };
                spawn_detached("bluetoothctl", &["power", target]);
                let app_r = app_bl.clone();
                glib::timeout_add_local_once(Duration::from_millis(700), move || {
                    refresh_net_bt_power_async(&app_r);
                });
            },
            Some(move || switch_center_view(&app_bi, CenterView::Bluetooth)),
        );

        let app_dnd = app.clone();
        let qs_dnd = make_qs_tile(
            "󰂛",
            "Do Not Disturb",
            "Alerts On",
            false,
            move || toggle_dnd(&app_dnd),
            None::<fn()>,
        );

        let app_pwr = app.clone();
        let app_pwri = app.clone();
        let qs_power = make_qs_tile(
            "󰓅",
            "Power",
            "Balanced",
            false,
            move || {
                let nxt = match app_pwr.borrow().power_profile.as_str() {
                    "power-saver" => "balanced",
                    "balanced" => "performance",
                    _ => "power-saver",
                };
                spawn_detached("powerprofilesctl", &["set", nxt]);
                let app_r = app_pwr.clone();
                glib::timeout_add_local_once(Duration::from_millis(200), move || {
                    refresh_net_bt_power_async(&app_r);
                });
            },
            Some(move || switch_center_view(&app_pwri, CenterView::Battery)),
        );

        let app_caf = app.clone();
        let qs_caffeine = make_qs_tile(
            "󰅶",
            "Caffeine",
            "Off",
            true,
            move || {
                let mut st = app_caf.borrow_mut();
                let active_running = st
                    .caffeine_proc
                    .as_mut()
                    .and_then(|c| c.try_wait().ok())
                    .map(|s| s.is_none())
                    .unwrap_or(false);
                if active_running {
                    if let Some(mut c) = st.caffeine_proc.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    set_class(&st.qs_caffeine.shell, "active", false);
                    st.qs_caffeine.sub.set_text("Off");
                } else {
                    match Command::new("systemd-inhibit")
                        .args([
                            "--what=idle",
                            "--who=LiquidBar",
                            "--why=Caffeine mode active",
                            "--mode=block",
                            "sleep",
                            "infinity",
                        ])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(child) => {
                            st.caffeine_proc = Some(child);
                            set_class(&st.qs_caffeine.shell, "active", true);
                            st.qs_caffeine.sub.set_text("Awake");
                        }
                        Err(_) => {
                            set_class(&st.qs_caffeine.shell, "active", false);
                            st.qs_caffeine.sub.set_text("Unavailable");
                        }
                    }
                }
            },
            None::<fn()>,
        );

        let app_shot = app.clone();
        let qs_shot = make_qs_tile(
            "󰄀",
            "Screenshot",
            "Capture",
            false,
            move || {
                close_center(&app_shot);
                glib::timeout_add_local_once(Duration::from_millis(160), || {
                    let fastshot = home_dir().join(".local/bin/fastshot.sh");
                    if fastshot.exists() {
                        spawn_detached(&fastshot.to_string_lossy(), &[]);
                    } else {
                        spawn_detached("cosmic-screenshot", &[]);
                    }
                });
            },
            None::<fn()>,
        );

        qs_grid.attach(&qs_wifi.shell, 0, 0, 1, 1);
        qs_grid.attach(&qs_bt.shell, 1, 0, 1, 1);
        qs_grid.attach(&qs_dnd.shell, 0, 1, 1, 1);
        qs_grid.attach(&qs_power.shell, 1, 1, 1, 1);
        qs_grid.attach(&qs_caffeine.shell, 0, 2, 1, 1);
        qs_grid.attach(&qs_shot.shell, 1, 2, 1, 1);

        let mut st = app.borrow_mut();
        st.qs_wifi = qs_wifi;
        st.qs_bt = qs_bt;
        st.qs_dnd = qs_dnd;
        st.qs_power = qs_power;
        st.qs_caffeine = qs_caffeine;
    }

    // Wire all window & widget signals
    {
        let st = app.borrow();
        wire_dock_bar(&app, &st.docks[0]);
    }
    {
        let a = app.clone();
        trigger_win.connect_enter_notify_event(move |_, _| {
            on_edge_event(&a);
            glib::Propagation::Proceed
        });
        let a = app.clone();
        trigger_win.connect_motion_notify_event(move |_, _| {
            on_edge_event(&a);
            glib::Propagation::Proceed
        });

        let a = app.clone();
        backdrop_ev.connect_button_press_event(move |_, _| {
            close_center(&a);
            close_overflow(&a);
            glib::Propagation::Stop
        });

        let a = app.clone();
        overflow_close_btn.connect_clicked(move |_| close_overflow(&a));
        let a = app.clone();
        overflow_win.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                close_overflow(&a);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        let a = app.clone();
        back_btn.connect_clicked(move |_| switch_center_view(&a, CenterView::Main));
        let a = app.clone();
        audio_detail_btn.connect_clicked(move |_| switch_center_view(&a, CenterView::Audio));
        let a = app.clone();
        bri_detail_btn.connect_clicked(move |_| switch_center_view(&a, CenterView::Display));

        let a = app.clone();
        center_win.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                let v = a.borrow().center_view;
                if matches!(v, CenterView::Main | CenterView::Notifications) {
                    close_center(&a);
                } else {
                    switch_center_view(&a, CenterView::Main);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        let a = app.clone();
        pin_btn.connect_clicked(move |_| toggle_pin(&a));
        let a = app.clone();
        settings_btn.connect_clicked(move |_| {
            close_center(&a);
            spawn_detached("cosmic-settings", &[]);
        });
        let a = app.clone();
        power_toggle_btn.connect_clicked(move |_| {
            let mut st = a.borrow_mut();
            st.power_menu_open = !st.power_menu_open;
            if st.power_menu_open {
                reveal_widget(st.power_strip.upcast_ref());
            } else {
                st.power_strip.hide();
            }
            st.sync_center_geometry(true);
        });
        let a = app.clone();
        sink_expand_btn.connect_clicked(move |_| {
            let open = {
                let mut st = a.borrow_mut();
                st.sink_menu_open = !st.sink_menu_open;
                st.sink_expand_icon
                    .set_text(if st.sink_menu_open { "󰍠" } else { "󰍝" });
                st.sink_menu_open
            };
            if open {
                rebuild_sink_list(&a);
            } else {
                let mut st = a.borrow_mut();
                st.sink_list_box.hide();
                st.sync_center_geometry(true);
            }
        });

        let updating_sliders = app.borrow().updating_sliders.clone();

        let a = app.clone();
        let upd = updating_sliders.clone();
        vol_scale.connect_value_changed(move |sc| {
            if upd.get() {
                return;
            }
            let mut st = a.borrow_mut();
            let val = sc.value().round() as i32;
            st.vol_pct_lbl.set_text(&format!("{val}%"));
            if let Some(id) = st.vol_debounce.take() {
                id.remove();
            }
            let a2 = a.clone();
            st.vol_debounce = Some(glib::timeout_add_local_once(
                Duration::from_millis(35),
                move || {
                    a2.borrow_mut().vol_debounce = None;
                    let arg = format!("{val}%");
                    spawn_detached("wpctl", &["set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", &arg]);
                },
            ));
        });

        let a = app.clone();
        let upd = updating_sliders.clone();
        mic_scale.connect_value_changed(move |sc| {
            if upd.get() {
                return;
            }
            let mut st = a.borrow_mut();
            let val = sc.value().round() as i32;
            st.mic_pct_lbl.set_text(&format!("{val}%"));
            if let Some(id) = st.mic_debounce.take() {
                id.remove();
            }
            let a2 = a.clone();
            st.mic_debounce = Some(glib::timeout_add_local_once(
                Duration::from_millis(35),
                move || {
                    a2.borrow_mut().mic_debounce = None;
                    let arg = format!("{val}%");
                    spawn_detached("wpctl", &["set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SOURCE@", &arg]);
                },
            ));
        });

        let a = app.clone();
        let upd = updating_sliders;
        bri_scale.connect_value_changed(move |sc| {
            if upd.get() {
                return;
            }
            let mut st = a.borrow_mut();
            let val = sc.value().round() as i32;
            st.bri_pct = val;
            let txt = format!("{val}%");
            for dock in &mut st.docks {
                dock.bar_bri_lbl.set_text(&txt);
                dock.anim.invalidate_snap();
            }
            st.bri_pct_lbl.set_text(&txt);
            if let Some(id) = st.bri_debounce.take() {
                id.remove();
            }
            let a2 = a.clone();
            st.bri_debounce = Some(glib::timeout_add_local_once(
                Duration::from_millis(30),
                move || {
                    let mut s = a2.borrow_mut();
                    s.bri_debounce = None;
                    s.set_brightness_pct(val);
                },
            ));
        });

        let a = app.clone();
        clear_btn.connect_clicked(move |_| clear_all_notifications(&a));

        let a = app.clone();
        toast_win.connect_enter_notify_event(move |_, _| {
            let mut st = a.borrow_mut();
            st.toast_hover = true;
            if let Some(id) = st.toast_timer.take() {
                id.remove();
            }
            glib::Propagation::Proceed
        });
        let a = app.clone();
        toast_win.connect_leave_notify_event(move |_, ev| {
            if ev.detail() == gdk::NotifyType::Inferior {
                return glib::Propagation::Proceed;
            }
            a.borrow_mut().toast_hover = false;
            reset_toast_timer(&a, 2200);
            glib::Propagation::Proceed
        });

        let a = app.clone();
        center_panel.connect_size_allocate(move |_, _| {
            let a2 = a.clone();
            glib::idle_add_local_once(move || {
                a2.borrow_mut().sync_center_geometry(true);
            });
        });
    }

    app.borrow().load_css();
    attach_sliding_blur(&app, &center_win, center_panel.upcast_ref(), 18, 26, false);
    attach_toast_blur(&app, &toast_win, toast_card.upcast_ref(), 20);
    attach_toast_blur(&app, &overflow_win, overflow_card.upcast_ref(), 20);

    {
        let mut st = app.borrow_mut();
        if let Ok(mon) = gio::File::for_path(css_path())
            .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        {
            let tx_c = tx.clone();
            mon.connect_changed(move |_, _, _, _| {
                let _ = tx_c.send(AppMsg::ReloadCss);
            });
            st._css_mon = Some(mon);
        }
        if let Ok(mon) = gio::File::for_path(cosmic_favs_path())
            .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        {
            let tx_f = tx.clone();
            mon.connect_changed(move |_, _, _, _| {
                let _ = tx_f.send(AppMsg::ReloadFavorites);
            });
            st._fav_mon = Some(mon);
        }
        st._dbus_mon = init_notification_monitor(tx.clone());
    }

    let app_rx = app.clone();
    rx.attach(None, move |msg| {
        match msg {
            AppMsg::Audio(snap) => {
                let sink_open = {
                    let mut st = app_rx.borrow_mut();
                    st.apply_audio(snap);
                    st.sink_menu_open
                };
                if sink_open {
                    rebuild_sink_list(&app_rx);
                }
            }
            AppMsg::NetBtPower(snap) => {
                app_rx.borrow_mut().apply_net_bt_power(snap);
            }
            AppMsg::Media(info) => {
                app_rx.borrow_mut().apply_media(info);
            }
            AppMsg::Notification {
                app_name,
                replaces_id,
                summary,
                body,
                urgency,
            } => {
                let (center_open, show_toast_item) = {
                    let mut st = app_rx.borrow_mut();
                    let id = st.next_nid;
                    st.next_nid += 1;
                    let item = NotificationItem {
                        id,
                        replaces_id,
                        app: app_name.clone(),
                        summary: if summary.is_empty() { app_name } else { summary },
                        body,
                        urgency,
                        ts: now_secs(),
                    };
                    if replaces_id > 0 {
                        st.notifications.retain(|n| n.replaces_id != replaces_id);
                    }
                    st.notifications.insert(0, item.clone());
                    st.notifications.truncate(50);
                    if !st.center_open {
                        st.unread_count += 1;
                    }
                    st.sync_badge();
                    let toast = if !st.center_open && !st.dnd {
                        Some(item)
                    } else {
                        None
                    };
                    (st.center_open, toast)
                };
                if center_open {
                    rebuild_notification_list(&app_rx);
                } else if let Some(item) = show_toast_item {
                    show_toast(&app_rx, item);
                }
            }
            AppMsg::WifiDetails(d) => render_wifi_details(&app_rx, d),
            AppMsg::BluetoothDetails(d) => render_bt_details(&app_rx, d),
            AppMsg::BatteryDetails(d) => render_battery_details(&app_rx, d),
            AppMsg::AudioDetails(d) => render_audio_details(&app_rx, d),
            AppMsg::DisplayDetails(d) => render_display_details(&app_rx, d),
            AppMsg::ReloadCss => {
                let mut st = app_rx.borrow_mut();
                st.load_css();
                st.invalidate_dock_snaps();
                st.center_anim.invalidate_snap();
            }
            AppMsg::ReloadFavorites => {
                {
                    let mut st = app_rx.borrow_mut();
                    st.apps.reload();
                    st.favorites = st.apps.load_favorites();
                }
                rebuild_apps_dock(&app_rx);
            }
        }
        glib::ControlFlow::Continue
    });

    app.borrow_mut().sync_dock_geometry(false);
    rebuild_apps_dock(&app);
    rebuild_notification_list(&app);
    let ws_fd = app.borrow().bridge.ws_fd;
    if ws_fd >= 0 {
        let app_ws = app.clone();
        glib::unix_fd_add_local(
            ws_fd,
            glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
            move |_, cond| {
                if cond.intersects(glib::IOCondition::HUP | glib::IOCondition::ERR) {
                    return glib::ControlFlow::Break;
                }
                let flags = app_ws.borrow().bridge.dispatch();
                if flags < 0 {
                    return glib::ControlFlow::Break;
                }
                if flags & 2 != 0 {
                    rebuild_apps_dock(&app_ws);
                }
                glib::ControlFlow::Continue
            },
        );
    }

    init_brightness_dbus(&app);
    init_ipc_server(&app);
    start_audio_watcher(tx.clone(), running.clone());
    start_media_watcher(tx, running);

    app.borrow_mut().refresh_clock();
    app.borrow_mut().refresh_battery();
    refresh_audio_async(&app);
    refresh_net_bt_power_async(&app);

    let app_1s = app.clone();
    glib::timeout_add_seconds_local(1, move || {
        let mut st = app_1s.borrow_mut();
        if st.any_bar_visible() || st.center_open {
            st.refresh_clock();
        }
        glib::ControlFlow::Continue
    });

    // Live refresh hardware stats & open Inspector every 2s only when visible
    let app_2s = app.clone();
    glib::timeout_add_seconds_local(2, move || {
        let (active, view, rebuild_notif) = {
            let mut st = app_2s.borrow_mut();
            let active = st.any_bar_visible() || st.center_open;
            if active {
                st.refresh_battery();
            }
            (
                active,
                if st.center_open { st.center_view } else { CenterView::Main },
                st.center_open
                    && matches!(st.center_view, CenterView::Main | CenterView::Notifications)
                    && !st.notifications.is_empty(),
            )
        };
        if active {
            refresh_net_bt_power_async(&app_2s);
        }
        if !matches!(view, CenterView::Main | CenterView::Notifications)
            && (now_secs() - app_2s.borrow().last_btn_anim_ts >= 0.5)
        {
            trigger_inspector_refresh(&app_2s, view, false);
        }
        if rebuild_notif {
            rebuild_notification_list(&app_2s);
        }
        glib::ControlFlow::Continue
    });

    for sig in [libc::SIGINT, libc::SIGTERM] {
        let app_sig = app.clone();
        glib::unix_signal_add_local(sig, move || {
            app_sig.borrow_mut().cleanup();
            gtk::main_quit();
            glib::ControlFlow::Break
        });
    }

    show_bar(&app, true);
    gtk::main();
    app.borrow_mut().cleanup();
    0
}

fn self_check() -> i32 {
    if gtk::init().is_err() {
        eprintln!("GTK init failed");
        return 1;
    }
    let prov = gtk::CssProvider::new();
    prov.load_from_path(&css_path().to_string_lossy())
        .expect("style.css failed to parse");
    let reg = AppRegistry::new();
    assert!(!reg.load_favorites().is_empty(), "expected COSMIC favorites");
    let bridge = WaylandBridge::init();
    assert!(bridge.blur_ok, "ext_background_effect_manager_v1 blur not active");
    assert!(bridge.ws_fd >= 0, "ext_workspace_manager_v1 fd missing");
    let _ = bridge.workspaces();
    let _ = bridge.toplevels();
    bridge.cleanup();
    assert!(query_battery_details().present);
    assert!(!query_display_details().displays.is_empty());
    println!("self-check passed");
    0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        Some("--self-check") => self_check(),
        Some("--ipc") => {
            let cmd = args.get(2).map(String::as_str).unwrap_or("ping");
            match send_ipc(cmd) {
                Some(resp) => {
                    if !resp.is_empty() {
                        println!("{resp}");
                    }
                    0
                }
                None => 1,
            }
        }
        _ => build_and_run(),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(id: &str, open: bool, active: bool) -> DockEntry {
        let wins = if open {
            vec![ffi::ToplevelInfo {
                idx: 1,
                app_id: id.into(),
                title: id.into(),
                active,
                minimized: false,
            }]
        } else {
            Vec::new()
        };
        (id.into(), id.into(), wins)
    }

    #[test]
    fn overflow_partition_keeps_open_unpinned_apps_visible() {
        let entries = vec![
            mk_entry("pin1", false, false),
            mk_entry("pin2", false, false),
            mk_entry("pin3", true, false),
            mk_entry("pin4", false, false),
            mk_entry("open_unpinned", true, true),
        ];
        let (vis, ov) = partition_dock_entries(entries.clone(), 4);
        let vis_keys: Vec<_> = vis.iter().map(|e| e.0.as_str()).collect();
        let ov_keys: Vec<_> = ov.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(vis_keys, vec!["pin1", "pin3", "open_unpinned"]);
        assert_eq!(ov_keys, vec!["pin2", "pin4"]);

        let (no_ov_vis, no_ov) = partition_dock_entries(entries, 5);
        assert_eq!(no_ov_vis.len(), 5);
        assert!(no_ov.is_empty());
    }

    #[test]
    fn stack_geometry_spaces_bars_and_overlays_without_overlap() {
        assert_eq!(stack_right_margin(0, 62), 5);
        assert_eq!(stack_right_margin(1, 62), 73);
        assert_eq!(stack_right_margin(2, 62), 141);
        assert_eq!(overlay_right_margin(0, 62), 4);
        assert_eq!(overlay_right_margin(1, 62), 78);
        assert_eq!(overlay_right_margin(2, 62), 146);
        assert!(max_stack_count(2057, 62) > 3);
        assert_eq!(max_stack_count(100, 62), 1);
    }

    #[test]
    fn edge_trigger_ignores_when_bar_visible_or_animating() {
        assert!(should_open_from_edge(false, false));
        assert!(!should_open_from_edge(true, false));
        assert!(!should_open_from_edge(false, true));
        assert!(!should_open_from_edge(true, true));
    }
}
