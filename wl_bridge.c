#define _GNU_SOURCE
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>

#include <wayland-client.h>
#include <gdk/gdk.h>
#include <gdk/gdkwayland.h>

#include "proto/ext-background-effect-v1.h"
#include "proto/ext-workspace-v1.h"
#include "proto/ext-foreign-toplevel-list-v1.h"
#include "proto/cosmic-workspace-unstable-v1.h"
#include "proto/cosmic-toplevel-info-unstable-v1.h"
#include "proto/cosmic-toplevel-management-unstable-v1.h"

/* ======================== BLUR (ext-background-effect-v1) ======================== */

#define MAX_BLUR_SURFACES 64

typedef struct {
    void *gdk_win;
    struct wl_surface *surface;
    uint32_t surface_id;
    struct ext_background_effect_surface_v1 *effect;
} BlurEntry;

static struct wl_display *g_gdk_dpy = NULL;
static struct wl_registry *g_gdk_reg = NULL;
static struct wl_compositor *g_compositor = NULL;
static struct ext_background_effect_manager_v1 *g_blur_mgr = NULL;
static uint32_t g_blur_caps = 0;
static BlurEntry g_blurs[MAX_BLUR_SURFACES];

static void blur_mgr_capabilities(void *data,
                                  struct ext_background_effect_manager_v1 *mgr,
                                  uint32_t flags) {
    (void)data;
    (void)mgr;
    g_blur_caps = flags;
}

static const struct ext_background_effect_manager_v1_listener blur_mgr_listener = {
    .capabilities = blur_mgr_capabilities,
};

static void gdk_reg_global(void *data, struct wl_registry *reg, uint32_t name,
                           const char *iface, uint32_t version) {
    (void)data;
    if (strcmp(iface, wl_compositor_interface.name) == 0 && !g_compositor) {
        uint32_t v = version < 4 ? version : 4;
        g_compositor = wl_registry_bind(reg, name, &wl_compositor_interface, v);
    } else if (strcmp(iface, ext_background_effect_manager_v1_interface.name) == 0 && !g_blur_mgr) {
        g_blur_mgr = wl_registry_bind(reg, name, &ext_background_effect_manager_v1_interface, 1);
        ext_background_effect_manager_v1_add_listener(g_blur_mgr, &blur_mgr_listener, NULL);
    }
}

static void gdk_reg_global_remove(void *data, struct wl_registry *reg, uint32_t name) {
    (void)data; (void)reg; (void)name;
}

static const struct wl_registry_listener gdk_reg_listener = {
    .global = gdk_reg_global,
    .global_remove = gdk_reg_global_remove,
};

int wl_blur_init(void *gdk_display_ptr) {
    if (!gdk_display_ptr) return 0;
    if (g_blur_mgr && g_compositor) return 1;

    GdkDisplay *disp = GDK_DISPLAY(gdk_display_ptr);
    if (!GDK_IS_WAYLAND_DISPLAY(disp)) return 0;

    g_gdk_dpy = gdk_wayland_display_get_wl_display(disp);
    if (!g_gdk_dpy) return 0;

    g_gdk_reg = wl_display_get_registry(g_gdk_dpy);
    wl_registry_add_listener(g_gdk_reg, &gdk_reg_listener, NULL);
    wl_display_roundtrip(g_gdk_dpy);
    wl_display_roundtrip(g_gdk_dpy);

    return (g_blur_mgr != NULL && g_compositor != NULL) ? 1 : 0;
}

int wl_blur_supported(void) {
    return (g_blur_mgr != NULL && g_compositor != NULL &&
            (g_blur_caps & EXT_BACKGROUND_EFFECT_MANAGER_V1_CAPABILITY_BLUR)) ? 1 : 0;
}

static BlurEntry *find_blur(void *gdk_win, struct wl_surface *surface, bool create) {
    uint32_t sid = surface ? wl_proxy_get_id((struct wl_proxy *)surface) : 0;
    BlurEntry *empty = NULL;
    for (int i = 0; i < MAX_BLUR_SURFACES; i++) {
        if (g_blurs[i].gdk_win == gdk_win) {
            if (create && (g_blurs[i].surface != surface || g_blurs[i].surface_id != sid)) {
                if (g_blurs[i].effect) {
                    ext_background_effect_surface_v1_destroy(g_blurs[i].effect);
                }
                g_blurs[i].surface = surface;
                g_blurs[i].surface_id = sid;
                g_blurs[i].effect = ext_background_effect_manager_v1_get_background_effect(g_blur_mgr, surface);
            }
            return &g_blurs[i];
        }
        if (!empty && g_blurs[i].gdk_win == NULL) empty = &g_blurs[i];
    }
    if (create && empty && surface) {
        empty->gdk_win = gdk_win;
        empty->surface = surface;
        empty->surface_id = sid;
        empty->effect = ext_background_effect_manager_v1_get_background_effect(g_blur_mgr, surface);
        return empty;
    }
    return NULL;
}

int wl_blur_set_rounded(void *gdk_window_ptr, int x, int y, int w, int h, int radius) {
    if (!g_blur_mgr || !g_compositor || !gdk_window_ptr) return 0;
    if (w <= 0 || h <= 0) return 0;

    GdkWindow *win = GDK_WINDOW(gdk_window_ptr);
    if (!GDK_IS_WAYLAND_WINDOW(win)) return 0;

    struct wl_surface *surface = gdk_wayland_window_get_wl_surface(win);
    if (!surface) return 0;

    BlurEntry *entry = find_blur(gdk_window_ptr, surface, true);
    if (!entry || !entry->effect) return 0;

    struct wl_region *region = wl_compositor_create_region(g_compositor);
    int r = radius;
    if (r < 0) r = 0;
    if (r * 2 > w) r = w / 2;
    if (r * 2 > h) r = h / 2;

    if (r == 0) {
        wl_region_add(region, x, y, w, h);
    } else {
        if (h > 2 * r) {
            wl_region_add(region, x, y + r, w, h - 2 * r);
        }
        double rf = (double)r;
        for (int row = 0; row < r; row++) {
            double dy = rf - ((double)row + 0.5);
            double chord = sqrt(rf * rf - dy * dy);
            int inset = (int)ceil(rf - chord);
            if (inset < 0) inset = 0;
            int rw = w - 2 * inset;
            if (rw > 0) {
                wl_region_add(region, x + inset, y + row, rw, 1);
                wl_region_add(region, x + inset, y + h - 1 - row, rw, 1);
            }
        }
    }

    ext_background_effect_surface_v1_set_blur_region(entry->effect, region);
    wl_region_destroy(region);
    wl_display_flush(g_gdk_dpy);
    return 1;
}

void wl_blur_clear(void *gdk_window_ptr) {
    if (!gdk_window_ptr) return;
    BlurEntry *entry = find_blur(gdk_window_ptr, NULL, false);
    if (entry) {
        if (entry->effect) {
            ext_background_effect_surface_v1_destroy(entry->effect);
        }
        entry->gdk_win = NULL;
        entry->surface = NULL;
        entry->surface_id = 0;
        entry->effect = NULL;
        if (g_gdk_dpy) wl_display_flush(g_gdk_dpy);
    }
}

/* ======================== WORKSPACES + TOPLEVELS ======================== */

#define MAX_WORKSPACES 64
#define MAX_GROUPS 16
#define MAX_TOPLEVELS 128

typedef struct {
    struct ext_workspace_handle_v1 *handle;
    char id[128];
    char name[128];
    uint32_t state;
    uint32_t capabilities;
    uint32_t coord;
    bool has_coord;
    int order;
    bool alive;
} WsItem;

typedef struct {
    struct ext_foreign_toplevel_handle_v1 *ext_handle;
    struct zcosmic_toplevel_handle_v1 *cosmic_handle;
    char app_id[256];
    char title[256];
    char identifier[128];
    bool active;
    bool minimized;
    int order;
    bool alive;
} TlItem;

static struct wl_display *g_ws_dpy = NULL;
static struct wl_registry *g_ws_reg = NULL;
static struct wl_seat *g_seat = NULL;
static struct ext_workspace_manager_v1 *g_ws_mgr = NULL;
static struct ext_workspace_group_handle_v1 *g_groups[MAX_GROUPS];
static int g_group_count = 0;
static WsItem g_ws[MAX_WORKSPACES];
static int g_ws_seq = 0;
static bool g_ws_dirty = false;
static char g_ws_json[16384];

static struct ext_foreign_toplevel_list_v1 *g_tl_list = NULL;
static struct zcosmic_toplevel_info_v1 *g_tl_info = NULL;
static struct zcosmic_toplevel_manager_v1 *g_tl_mgr = NULL;
static TlItem g_tl[MAX_TOPLEVELS];
static int g_tl_seq = 0;
static bool g_tl_dirty = false;
static char g_tl_json[65536];

static size_t json_escape(char *dst, size_t cap, const char *src) {
    size_t n = 0;
    for (; *src && n + 2 < cap; src++) {
        if (*src == '"' || *src == '\\') {
            dst[n++] = '\\';
            dst[n++] = *src;
        } else if ((unsigned char)*src >= 0x20) {
            dst[n++] = *src;
        }
    }
    dst[n] = '\0';
    return n;
}

/* --- Workspace listeners --- */

static void ws_handle_id(void *data, struct ext_workspace_handle_v1 *h, const char *id) {
    (void)h;
    WsItem *item = (WsItem *)data;
    snprintf(item->id, sizeof(item->id), "%s", id ? id : "");
}

static void ws_handle_name(void *data, struct ext_workspace_handle_v1 *h, const char *name) {
    (void)h;
    WsItem *item = (WsItem *)data;
    snprintf(item->name, sizeof(item->name), "%s", name ? name : "");
}

static void ws_handle_coordinates(void *data, struct ext_workspace_handle_v1 *h,
                                  struct wl_array *coords) {
    (void)h;
    WsItem *item = (WsItem *)data;
    if (coords && coords->size >= sizeof(uint32_t)) {
        item->coord = *(uint32_t *)coords->data;
        item->has_coord = true;
    }
}

static void ws_handle_state(void *data, struct ext_workspace_handle_v1 *h, uint32_t state) {
    (void)h;
    WsItem *item = (WsItem *)data;
    item->state = state;
}

static void ws_handle_capabilities(void *data, struct ext_workspace_handle_v1 *h, uint32_t caps) {
    (void)h;
    WsItem *item = (WsItem *)data;
    item->capabilities = caps;
}

static void ws_handle_removed(void *data, struct ext_workspace_handle_v1 *h) {
    WsItem *item = (WsItem *)data;
    ext_workspace_handle_v1_destroy(h);
    memset(item, 0, sizeof(*item));
    g_ws_dirty = true;
}

static const struct ext_workspace_handle_v1_listener ws_handle_listener = {
    .id = ws_handle_id,
    .name = ws_handle_name,
    .coordinates = ws_handle_coordinates,
    .state = ws_handle_state,
    .capabilities = ws_handle_capabilities,
    .removed = ws_handle_removed,
};

static void grp_caps(void *d, struct ext_workspace_group_handle_v1 *g, uint32_t c) { (void)d;(void)g;(void)c; }
static void grp_out_enter(void *d, struct ext_workspace_group_handle_v1 *g, struct wl_output *o) { (void)d;(void)g;(void)o; }
static void grp_out_leave(void *d, struct ext_workspace_group_handle_v1 *g, struct wl_output *o) { (void)d;(void)g;(void)o; }
static void grp_ws_enter(void *d, struct ext_workspace_group_handle_v1 *g, struct ext_workspace_handle_v1 *w) { (void)d;(void)g;(void)w; }
static void grp_ws_leave(void *d, struct ext_workspace_group_handle_v1 *g, struct ext_workspace_handle_v1 *w) { (void)d;(void)g;(void)w; }
static void grp_removed(void *d, struct ext_workspace_group_handle_v1 *g) {
    (void)d;
    ext_workspace_group_handle_v1_destroy(g);
}

static const struct ext_workspace_group_handle_v1_listener grp_listener = {
    .capabilities = grp_caps,
    .output_enter = grp_out_enter,
    .output_leave = grp_out_leave,
    .workspace_enter = grp_ws_enter,
    .workspace_leave = grp_ws_leave,
    .removed = grp_removed,
};

static void mgr_workspace_group(void *data, struct ext_workspace_manager_v1 *mgr,
                                struct ext_workspace_group_handle_v1 *group) {
    (void)data; (void)mgr;
    if (g_group_count < MAX_GROUPS) g_groups[g_group_count++] = group;
    ext_workspace_group_handle_v1_add_listener(group, &grp_listener, NULL);
}

static void mgr_workspace(void *data, struct ext_workspace_manager_v1 *mgr,
                          struct ext_workspace_handle_v1 *ws) {
    (void)data; (void)mgr;
    for (int i = 0; i < MAX_WORKSPACES; i++) {
        if (!g_ws[i].alive) {
            memset(&g_ws[i], 0, sizeof(g_ws[i]));
            g_ws[i].handle = ws;
            g_ws[i].alive = true;
            g_ws[i].order = g_ws_seq++;
            ext_workspace_handle_v1_add_listener(ws, &ws_handle_listener, &g_ws[i]);
            return;
        }
    }
    ext_workspace_handle_v1_destroy(ws);
}

static void mgr_done(void *data, struct ext_workspace_manager_v1 *mgr) {
    (void)data; (void)mgr;
    g_ws_dirty = true;
}

static void mgr_finished(void *data, struct ext_workspace_manager_v1 *mgr) {
    (void)data;
    ext_workspace_manager_v1_destroy(mgr);
    g_ws_mgr = NULL;
}

static const struct ext_workspace_manager_v1_listener ws_mgr_listener = {
    .workspace_group = mgr_workspace_group,
    .workspace = mgr_workspace,
    .done = mgr_done,
    .finished = mgr_finished,
};

/* --- Toplevel listeners (ext-foreign-toplevel-list + zcosmic-toplevel-info/management) --- */

static void ctl_closed(void *d, struct zcosmic_toplevel_handle_v1 *h) { (void)d;(void)h; }
static void ctl_done(void *d, struct zcosmic_toplevel_handle_v1 *h) { (void)d;(void)h; g_tl_dirty = true; }
static void ctl_title(void *d, struct zcosmic_toplevel_handle_v1 *h, const char *t) { (void)d;(void)h;(void)t; }
static void ctl_app_id(void *d, struct zcosmic_toplevel_handle_v1 *h, const char *a) { (void)d;(void)h;(void)a; }
static void ctl_out_enter(void *d, struct zcosmic_toplevel_handle_v1 *h, struct wl_output *o) { (void)d;(void)h;(void)o; }
static void ctl_out_leave(void *d, struct zcosmic_toplevel_handle_v1 *h, struct wl_output *o) { (void)d;(void)h;(void)o; }
static void ctl_ws_enter(void *d, struct zcosmic_toplevel_handle_v1 *h, struct zcosmic_workspace_handle_v1 *w) { (void)d;(void)h;(void)w; }
static void ctl_ws_leave(void *d, struct zcosmic_toplevel_handle_v1 *h, struct zcosmic_workspace_handle_v1 *w) { (void)d;(void)h;(void)w; }
static void ctl_geom(void *d, struct zcosmic_toplevel_handle_v1 *h, struct wl_output *o, int32_t x, int32_t y, int32_t w, int32_t hi) {
    (void)d;(void)h;(void)o;(void)x;(void)y;(void)w;(void)hi;
}
static void ctl_ext_ws_enter(void *d, struct zcosmic_toplevel_handle_v1 *h, struct ext_workspace_handle_v1 *w) { (void)d;(void)h;(void)w; }
static void ctl_ext_ws_leave(void *d, struct zcosmic_toplevel_handle_v1 *h, struct ext_workspace_handle_v1 *w) { (void)d;(void)h;(void)w; }

static void ctl_state(void *data, struct zcosmic_toplevel_handle_v1 *h, struct wl_array *states) {
    (void)h;
    TlItem *item = (TlItem *)data;
    bool act = false, min = false;
    uint32_t *st;
    wl_array_for_each(st, states) {
        if (*st == ZCOSMIC_TOPLEVEL_HANDLE_V1_STATE_ACTIVATED) act = true;
        if (*st == ZCOSMIC_TOPLEVEL_HANDLE_V1_STATE_MINIMIZED) min = true;
    }
    if (item->active != act || item->minimized != min) {
        item->active = act;
        item->minimized = min;
        g_tl_dirty = true;
    }
}

static const struct zcosmic_toplevel_handle_v1_listener cosmic_tl_listener = {
    .closed = ctl_closed,
    .done = ctl_done,
    .title = ctl_title,
    .app_id = ctl_app_id,
    .output_enter = ctl_out_enter,
    .output_leave = ctl_out_leave,
    .workspace_enter = ctl_ws_enter,
    .workspace_leave = ctl_ws_leave,
    .state = ctl_state,
    .geometry = ctl_geom,
    .ext_workspace_enter = ctl_ext_ws_enter,
    .ext_workspace_leave = ctl_ext_ws_leave,
};

static void attach_cosmic_toplevel(TlItem *item) {
    if (!g_tl_info || !item->ext_handle || item->cosmic_handle) return;
    item->cosmic_handle = zcosmic_toplevel_info_v1_get_cosmic_toplevel(g_tl_info, item->ext_handle);
    if (item->cosmic_handle) {
        zcosmic_toplevel_handle_v1_add_listener(item->cosmic_handle, &cosmic_tl_listener, item);
    }
}

static void ext_tl_title(void *data, struct ext_foreign_toplevel_handle_v1 *h, const char *title) {
    (void)h;
    TlItem *item = (TlItem *)data;
    snprintf(item->title, sizeof(item->title), "%s", title ? title : "");
    g_tl_dirty = true;
}

static void ext_tl_app_id(void *data, struct ext_foreign_toplevel_handle_v1 *h, const char *app_id) {
    (void)h;
    TlItem *item = (TlItem *)data;
    snprintf(item->app_id, sizeof(item->app_id), "%s", app_id ? app_id : "");
    g_tl_dirty = true;
}

static void ext_tl_identifier(void *data, struct ext_foreign_toplevel_handle_v1 *h, const char *ident) {
    (void)h;
    TlItem *item = (TlItem *)data;
    snprintf(item->identifier, sizeof(item->identifier), "%s", ident ? ident : "");
}

static void ext_tl_done(void *data, struct ext_foreign_toplevel_handle_v1 *h) {
    (void)h;
    TlItem *item = (TlItem *)data;
    attach_cosmic_toplevel(item);
    g_tl_dirty = true;
}

static void ext_tl_closed(void *data, struct ext_foreign_toplevel_handle_v1 *h) {
    TlItem *item = (TlItem *)data;
    if (item->cosmic_handle) {
        zcosmic_toplevel_handle_v1_destroy(item->cosmic_handle);
    }
    ext_foreign_toplevel_handle_v1_destroy(h);
    memset(item, 0, sizeof(*item));
    g_tl_dirty = true;
}

static const struct ext_foreign_toplevel_handle_v1_listener ext_tl_listener = {
    .closed = ext_tl_closed,
    .done = ext_tl_done,
    .title = ext_tl_title,
    .app_id = ext_tl_app_id,
    .identifier = ext_tl_identifier,
};

static void tl_list_toplevel(void *data, struct ext_foreign_toplevel_list_v1 *list,
                             struct ext_foreign_toplevel_handle_v1 *handle) {
    (void)data; (void)list;
    for (int i = 0; i < MAX_TOPLEVELS; i++) {
        if (!g_tl[i].alive) {
            memset(&g_tl[i], 0, sizeof(g_tl[i]));
            g_tl[i].ext_handle = handle;
            g_tl[i].alive = true;
            g_tl[i].order = g_tl_seq++;
            ext_foreign_toplevel_handle_v1_add_listener(handle, &ext_tl_listener, &g_tl[i]);
            attach_cosmic_toplevel(&g_tl[i]);
            return;
        }
    }
    ext_foreign_toplevel_handle_v1_destroy(handle);
}

static void tl_list_finished(void *data, struct ext_foreign_toplevel_list_v1 *list) {
    (void)data;
    ext_foreign_toplevel_list_v1_destroy(list);
    g_tl_list = NULL;
}

static const struct ext_foreign_toplevel_list_v1_listener tl_list_listener = {
    .toplevel = tl_list_toplevel,
    .finished = tl_list_finished,
};

static void tl_info_toplevel(void *d, struct zcosmic_toplevel_info_v1 *i, struct zcosmic_toplevel_handle_v1 *h) {
    (void)d;(void)i;
    if (h) zcosmic_toplevel_handle_v1_destroy(h);
}
static void tl_info_finished(void *d, struct zcosmic_toplevel_info_v1 *i) { (void)d;(void)i; }
static void tl_info_done(void *d, struct zcosmic_toplevel_info_v1 *i) { (void)d;(void)i; g_tl_dirty = true; }

static const struct zcosmic_toplevel_info_v1_listener tl_info_listener = {
    .toplevel = tl_info_toplevel,
    .finished = tl_info_finished,
    .done = tl_info_done,
};

static void tl_mgr_caps(void *d, struct zcosmic_toplevel_manager_v1 *m, struct wl_array *c) { (void)d;(void)m;(void)c; }

static const struct zcosmic_toplevel_manager_v1_listener tl_mgr_listener = {
    .capabilities = tl_mgr_caps,
};

/* --- Registry for workspaces + toplevels --- */

static void ws_reg_global(void *data, struct wl_registry *reg, uint32_t name,
                          const char *iface, uint32_t version) {
    (void)data;
    if (strcmp(iface, ext_workspace_manager_v1_interface.name) == 0 && !g_ws_mgr) {
        g_ws_mgr = wl_registry_bind(reg, name, &ext_workspace_manager_v1_interface, 1);
        ext_workspace_manager_v1_add_listener(g_ws_mgr, &ws_mgr_listener, NULL);
    } else if (strcmp(iface, wl_seat_interface.name) == 0 && !g_seat) {
        g_seat = wl_registry_bind(reg, name, &wl_seat_interface, 1);
    } else if (strcmp(iface, ext_foreign_toplevel_list_v1_interface.name) == 0 && !g_tl_list) {
        g_tl_list = wl_registry_bind(reg, name, &ext_foreign_toplevel_list_v1_interface, 1);
        ext_foreign_toplevel_list_v1_add_listener(g_tl_list, &tl_list_listener, NULL);
    } else if (strcmp(iface, zcosmic_toplevel_info_v1_interface.name) == 0 && !g_tl_info) {
        uint32_t v = version < 3 ? version : 3;
        g_tl_info = wl_registry_bind(reg, name, &zcosmic_toplevel_info_v1_interface, v);
        zcosmic_toplevel_info_v1_add_listener(g_tl_info, &tl_info_listener, NULL);
    } else if (strcmp(iface, zcosmic_toplevel_manager_v1_interface.name) == 0 && !g_tl_mgr) {
        uint32_t v = version < 4 ? version : 4;
        g_tl_mgr = wl_registry_bind(reg, name, &zcosmic_toplevel_manager_v1_interface, v);
        zcosmic_toplevel_manager_v1_add_listener(g_tl_mgr, &tl_mgr_listener, NULL);
    }
}

static void ws_reg_remove(void *data, struct wl_registry *reg, uint32_t name) {
    (void)data; (void)reg; (void)name;
}

static const struct wl_registry_listener ws_reg_listener = {
    .global = ws_reg_global,
    .global_remove = ws_reg_remove,
};

int ws_init(void) {
    if (g_ws_dpy) return wl_display_get_fd(g_ws_dpy);
    g_ws_dpy = wl_display_connect(NULL);
    if (!g_ws_dpy) return -1;

    g_ws_reg = wl_display_get_registry(g_ws_dpy);
    wl_registry_add_listener(g_ws_reg, &ws_reg_listener, NULL);
    wl_display_roundtrip(g_ws_dpy);
    wl_display_roundtrip(g_ws_dpy);
    /* Attach cosmic handles for any toplevels announced before g_tl_info bound */
    for (int i = 0; i < MAX_TOPLEVELS; i++) {
        if (g_tl[i].alive) attach_cosmic_toplevel(&g_tl[i]);
    }
    wl_display_roundtrip(g_ws_dpy);
    g_ws_dirty = true;
    g_tl_dirty = true;
    return wl_display_get_fd(g_ws_dpy);
}

/* Bitmask return: bit 0 = workspaces changed, bit 1 = toplevels changed, -1 = error */
int ws_dispatch(void) {
    if (!g_ws_dpy) return -1;
    while (wl_display_prepare_read(g_ws_dpy) != 0) {
        if (wl_display_dispatch_pending(g_ws_dpy) < 0) return -1;
    }
    if (wl_display_flush(g_ws_dpy) < 0 && errno != EAGAIN) {
        wl_display_cancel_read(g_ws_dpy);
        return -1;
    }
    if (wl_display_read_events(g_ws_dpy) < 0) return -1;
    if (wl_display_dispatch_pending(g_ws_dpy) < 0) return -1;

    int flags = (g_ws_dirty ? 1 : 0) | (g_tl_dirty ? 2 : 0);
    g_ws_dirty = false;
    g_tl_dirty = false;
    return flags;
}

static int cmp_ws_idx(const void *a, const void *b) {
    int ia = *(const int *)a;
    int ib = *(const int *)b;
    const WsItem *wa = &g_ws[ia];
    const WsItem *wb = &g_ws[ib];
    if (wa->has_coord && wb->has_coord && wa->coord != wb->coord) {
        return (wa->coord < wb->coord) ? -1 : 1;
    }
    int na = atoi(wa->name);
    int nb = atoi(wb->name);
    if (na > 0 && nb > 0 && na != nb) return na - nb;
    return wa->order - wb->order;
}

const char *ws_get_json(void) {
    int indices[MAX_WORKSPACES];
    int count = 0;
    for (int i = 0; i < MAX_WORKSPACES; i++) {
        if (g_ws[i].alive) indices[count++] = i;
    }
    qsort(indices, count, sizeof(int), cmp_ws_idx);

    size_t pos = 0;
    pos += snprintf(g_ws_json + pos, sizeof(g_ws_json) - pos, "[");
    for (int k = 0; k < count; k++) {
        int i = indices[k];
        WsItem *w = &g_ws[i];
        char ename[256];
        json_escape(ename, sizeof(ename), w->name[0] ? w->name : "?");
        bool active = (w->state & EXT_WORKSPACE_HANDLE_V1_STATE_ACTIVE) != 0;
        bool urgent = (w->state & EXT_WORKSPACE_HANDLE_V1_STATE_URGENT) != 0;
        bool hidden = (w->state & EXT_WORKSPACE_HANDLE_V1_STATE_HIDDEN) != 0;
        pos += snprintf(g_ws_json + pos, sizeof(g_ws_json) - pos,
                        "%s{\"idx\":%d,\"name\":\"%s\",\"active\":%s,\"urgent\":%s,\"hidden\":%s}",
                        k > 0 ? "," : "", i, ename,
                        active ? "true" : "false",
                        urgent ? "true" : "false",
                        hidden ? "true" : "false");
        if (pos + 64 >= sizeof(g_ws_json)) break;
    }
    snprintf(g_ws_json + pos, sizeof(g_ws_json) - pos, "]");
    return g_ws_json;
}

int ws_activate(int idx) {
    if (!g_ws_dpy || !g_ws_mgr) return 0;
    if (idx < 0 || idx >= MAX_WORKSPACES || !g_ws[idx].alive || !g_ws[idx].handle) return 0;
    ext_workspace_handle_v1_activate(g_ws[idx].handle);
    ext_workspace_manager_v1_commit(g_ws_mgr);
    wl_display_flush(g_ws_dpy);
    return 1;
}

int ws_cycle(int delta) {
    if (!g_ws_dpy || !g_ws_mgr || delta == 0) return 0;
    int indices[MAX_WORKSPACES];
    int count = 0;
    for (int i = 0; i < MAX_WORKSPACES; i++) {
        if (g_ws[i].alive) indices[count++] = i;
    }
    if (count <= 1) return 0;
    qsort(indices, count, sizeof(int), cmp_ws_idx);
    int cur = 0;
    for (int k = 0; k < count; k++) {
        if (g_ws[indices[k]].state & EXT_WORKSPACE_HANDLE_V1_STATE_ACTIVE) {
            cur = k;
            break;
        }
    }
    int next = (cur + delta) % count;
    if (next < 0) next += count;
    return ws_activate(indices[next]);
}

static int cmp_tl_idx(const void *a, const void *b) {
    return g_tl[*(const int *)a].order - g_tl[*(const int *)b].order;
}

const char *tl_get_json(void) {
    int indices[MAX_TOPLEVELS];
    int count = 0;
    for (int i = 0; i < MAX_TOPLEVELS; i++) {
        if (g_tl[i].alive) indices[count++] = i;
    }
    qsort(indices, count, sizeof(int), cmp_tl_idx);

    size_t pos = 0;
    pos += snprintf(g_tl_json + pos, sizeof(g_tl_json) - pos, "[");
    for (int k = 0; k < count; k++) {
        int i = indices[k];
        TlItem *t = &g_tl[i];
        char eapp[512], etitle[512];
        json_escape(eapp, sizeof(eapp), t->app_id);
        json_escape(etitle, sizeof(etitle), t->title);
        pos += snprintf(g_tl_json + pos, sizeof(g_tl_json) - pos,
                        "%s{\"idx\":%d,\"app_id\":\"%s\",\"title\":\"%s\",\"active\":%s,\"minimized\":%s}",
                        k > 0 ? "," : "", i, eapp, etitle,
                        t->active ? "true" : "false",
                        t->minimized ? "true" : "false");
        if (pos + 256 >= sizeof(g_tl_json)) break;
    }
    snprintf(g_tl_json + pos, sizeof(g_tl_json) - pos, "]");
    return g_tl_json;
}

int tl_activate(int idx) {
    if (!g_ws_dpy || !g_tl_mgr || !g_seat) return 0;
    if (idx < 0 || idx >= MAX_TOPLEVELS || !g_tl[idx].alive) return 0;
    if (!g_tl[idx].cosmic_handle) attach_cosmic_toplevel(&g_tl[idx]);
    if (!g_tl[idx].cosmic_handle) return 0;
    if (g_tl[idx].minimized) {
        zcosmic_toplevel_manager_v1_unset_minimized(g_tl_mgr, g_tl[idx].cosmic_handle);
    }
    zcosmic_toplevel_manager_v1_activate(g_tl_mgr, g_tl[idx].cosmic_handle, g_seat);
    wl_display_flush(g_ws_dpy);
    return 1;
}

int tl_close(int idx) {
    if (!g_ws_dpy || !g_tl_mgr) return 0;
    if (idx < 0 || idx >= MAX_TOPLEVELS || !g_tl[idx].alive || !g_tl[idx].cosmic_handle) return 0;
    zcosmic_toplevel_manager_v1_close(g_tl_mgr, g_tl[idx].cosmic_handle);
    wl_display_flush(g_ws_dpy);
    return 1;
}

void ws_cleanup(void) {
    for (int i = 0; i < MAX_TOPLEVELS; i++) {
        if (g_tl[i].alive) {
            if (g_tl[i].cosmic_handle) zcosmic_toplevel_handle_v1_destroy(g_tl[i].cosmic_handle);
            if (g_tl[i].ext_handle) ext_foreign_toplevel_handle_v1_destroy(g_tl[i].ext_handle);
        }
        memset(&g_tl[i], 0, sizeof(g_tl[i]));
    }
    if (g_tl_mgr) { zcosmic_toplevel_manager_v1_destroy(g_tl_mgr); g_tl_mgr = NULL; }
    if (g_tl_info) { zcosmic_toplevel_info_v1_destroy(g_tl_info); g_tl_info = NULL; }
    if (g_tl_list) { ext_foreign_toplevel_list_v1_destroy(g_tl_list); g_tl_list = NULL; }
    if (g_seat) { wl_seat_destroy(g_seat); g_seat = NULL; }

    for (int i = 0; i < MAX_WORKSPACES; i++) {
        if (g_ws[i].alive && g_ws[i].handle) {
            ext_workspace_handle_v1_destroy(g_ws[i].handle);
        }
        memset(&g_ws[i], 0, sizeof(g_ws[i]));
    }
    if (g_ws_mgr) { ext_workspace_manager_v1_destroy(g_ws_mgr); g_ws_mgr = NULL; }
    if (g_ws_reg) { wl_registry_destroy(g_ws_reg); g_ws_reg = NULL; }
    if (g_ws_dpy) { wl_display_disconnect(g_ws_dpy); g_ws_dpy = NULL; }
}
