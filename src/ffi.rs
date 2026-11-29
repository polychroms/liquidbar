use std::ffi::{c_char, c_int, c_void, CStr, CString};

use glib::ObjectType;
use serde::Deserialize;

#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub enum Layer {
    Background = 0,
    Bottom = 1,
    Top = 2,
    Overlay = 3,
}

#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub enum Edge {
    Left = 0,
    Right = 1,
    Top = 2,
    Bottom = 3,
}

#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub enum KeyboardMode {
    None = 0,
    Exclusive = 1,
    OnDemand = 2,
}

extern "C" {
    fn gtk_layer_init_for_window(window: *mut c_void);
    fn gtk_layer_set_namespace(window: *mut c_void, namespace: *const c_char);
    fn gtk_layer_set_layer(window: *mut c_void, layer: c_int);
    fn gtk_layer_set_anchor(window: *mut c_void, edge: c_int, anchor: c_int);
    fn gtk_layer_set_margin(window: *mut c_void, edge: c_int, margin: c_int);
    fn gtk_layer_set_exclusive_zone(window: *mut c_void, zone: c_int);
    fn gtk_layer_set_keyboard_mode(window: *mut c_void, mode: c_int);

    fn wl_blur_init(gdk_display: *mut c_void) -> c_int;
    fn wl_blur_supported() -> c_int;
    fn wl_blur_set_rounded(
        gdk_window: *mut c_void,
        x: c_int,
        y: c_int,
        w: c_int,
        h: c_int,
        radius: c_int,
    ) -> c_int;
    fn wl_blur_clear(gdk_window: *mut c_void);

    fn ws_init() -> c_int;
    fn ws_dispatch() -> c_int;
    fn ws_get_json() -> *const c_char;
    fn ws_activate(idx: c_int) -> c_int;
    fn ws_cycle(delta: c_int) -> c_int;

    fn tl_get_json() -> *const c_char;
    fn tl_activate(idx: c_int) -> c_int;
    fn ws_cleanup();
}

pub fn layer_init(win: &gtk::Window) {
    unsafe { gtk_layer_init_for_window(win.as_ptr() as *mut c_void) }
}

pub fn layer_set_namespace(win: &gtk::Window, ns: &str) {
    if let Ok(c) = CString::new(ns) {
        unsafe { gtk_layer_set_namespace(win.as_ptr() as *mut c_void, c.as_ptr()) }
    }
}

pub fn layer_set_layer(win: &gtk::Window, layer: Layer) {
    unsafe { gtk_layer_set_layer(win.as_ptr() as *mut c_void, layer as c_int) }
}

pub fn layer_set_anchor(win: &gtk::Window, edge: Edge, anchor: bool) {
    unsafe {
        gtk_layer_set_anchor(
            win.as_ptr() as *mut c_void,
            edge as c_int,
            if anchor { 1 } else { 0 },
        )
    }
}

pub fn layer_set_margin(win: &gtk::Window, edge: Edge, margin: i32) {
    unsafe { gtk_layer_set_margin(win.as_ptr() as *mut c_void, edge as c_int, margin) }
}

pub fn layer_set_exclusive_zone(win: &gtk::Window, zone: i32) {
    unsafe { gtk_layer_set_exclusive_zone(win.as_ptr() as *mut c_void, zone) }
}

pub fn layer_set_keyboard_mode(win: &gtk::Window, mode: KeyboardMode) {
    unsafe { gtk_layer_set_keyboard_mode(win.as_ptr() as *mut c_void, mode as c_int) }
}

#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize)]
pub struct WorkspaceInfo {
    pub idx: i32,
    pub name: String,
    pub active: bool,
    pub urgent: bool,
    pub hidden: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ToplevelInfo {
    pub idx: i32,
    pub app_id: String,
    pub title: String,
    pub active: bool,
    #[allow(dead_code)]
    pub minimized: bool,
}

pub struct WaylandBridge {
    pub blur_ok: bool,
    pub ws_fd: i32,
}

impl WaylandBridge {
    pub fn init() -> Self {
        let mut blur_ok = false;
        if let Some(disp) = gdk::Display::default() {
            unsafe {
                if wl_blur_init(disp.as_ptr() as *mut c_void) != 0 {
                    blur_ok = wl_blur_supported() != 0;
                }
            }
        }
        let ws_fd = unsafe { ws_init() };
        Self { blur_ok, ws_fd }
    }

    pub fn set_blur(&self, gdk_win: &gdk::Window, x: i32, y: i32, w: i32, h: i32, radius: i32) {
        if self.blur_ok && w > 4 && h > 4 {
            unsafe {
                wl_blur_set_rounded(gdk_win.as_ptr() as *mut c_void, x, y, w, h, radius);
            }
        }
    }

    pub fn clear_blur(&self, gdk_win: &gdk::Window) {
        unsafe {
            wl_blur_clear(gdk_win.as_ptr() as *mut c_void);
        }
    }

    pub fn dispatch(&self) -> i32 {
        if self.ws_fd < 0 {
            return -1;
        }
        unsafe { ws_dispatch() }
    }

    #[allow(dead_code)]
    pub fn workspaces(&self) -> Vec<WorkspaceInfo> {
        if self.ws_fd < 0 {
            return Vec::new();
        }
        unsafe {
            let ptr = ws_get_json();
            if ptr.is_null() {
                return Vec::new();
            }
            CStr::from_ptr(ptr)
                .to_str()
                .ok()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default()
        }
    }

    pub fn toplevels(&self) -> Vec<ToplevelInfo> {
        if self.ws_fd < 0 {
            return Vec::new();
        }
        unsafe {
            let ptr = tl_get_json();
            if ptr.is_null() {
                return Vec::new();
            }
            CStr::from_ptr(ptr)
                .to_str()
                .ok()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default()
        }
    }

    #[allow(dead_code)]
    pub fn activate_ws(&self, idx: i32) {
        if self.ws_fd >= 0 {
            unsafe {
                ws_activate(idx);
            }
        }
    }

    #[allow(dead_code)]
    pub fn cycle_ws(&self, delta: i32) {
        if self.ws_fd >= 0 {
            unsafe {
                ws_cycle(delta);
            }
        }
    }

    pub fn activate_toplevel(&self, idx: i32) {
        if self.ws_fd >= 0 {
            unsafe {
                tl_activate(idx);
            }
        }
    }

    pub fn cleanup(&self) {
        unsafe { ws_cleanup() }
    }
}
