# LiquidBar

Floating, auto-hide **liquid-glass right dock, Control Center, Notifications Center, and hardware inspectors** written in Rust (`gtk3` + `gtk-layer-shell`) with Wayland compositor blur (`ext_background_effect_v1`), HiDPI snapshot-cached 120Hz spring animations, and COSMIC / `ext-foreign-toplevel` window management.

## Features

- **Smooth 120Hz auto-hide edge dock**: edge hover reveals floating dock pill using snapshot-cached Cairo surfaces and critically-damped spring physics (`120Hz` frame clock), plus compositor backdrop blur via `wl_bridge.c`.
- **Full-width top Overview & App Launcher**: centered Arch launcher (`cosmic-launcher`), full-width Overview square (`cosmic-workspaces`), pinned + running apps with focus indicator dots.
- **Per-item hardware inspectors**: clicking any dock item highlights that trigger and opens live details & controls:
  - **Wi-Fi & Network**: signal, frequency/rate, IPv4/Gateway/DNS/MAC, live throughput, Tailscale status, interactive network switcher, scan.
  - **Bluetooth**: adapter state, connected device battery percentages, paired/available list, 6s discovery scan, connect/disconnect.
  - **Battery & Power**: wattage, voltage/current, remaining energy vs design capacity (health %), cycle count, and instant **Power Profile** (`Saver` / `Balanced` / `Perf`).
  - **Audio & Streams**: PipeWire/PulseAudio default output/input device switching plus per-app stream volume & mute controls.
  - **Display & Brightness**: `amdgpu_bl` / sysfs brightness slider & presets + `cosmic-randr` panel telemetry.
- **Dedicated Notifications Center vs Full Overview**:
  - **Bell button**: opens Notifications-only overview (`Clear all`, in-place `DND` pill, dismissible live cards + glass toasts).
  - **Bottom Control Center square**: opens the full Control Center (Wi-Fi, Bluetooth, DND, Caffeine, Power actions, Screenshot, sliders, MPRIS media player, Notifications).

## Quick Install

### One-line install (prebuilt `x86_64` release)

```bash
curl -fsSL https://github.com/polychroms/liquidbar/releases/latest/download/install.sh | bash
```

### From cloned source

```bash
git clone https://github.com/polychroms/liquidbar.git
cd liquidbar
./install.sh --from-source
```

Optional flags:

- `--hide-cosmic-panel` — disables the default COSMIC panel entries (`~/.config/cosmic/com.system76.CosmicPanel/v1/entries`) with a `.bak` backup.
- `--skip-deps` — skip `pacman` dependency installation.
- `--uninstall` — stop `liquidbar.service` and remove installed binaries/units.

## Dependencies (Arch Linux)

`gtk3`, `gtk-layer-shell`, `wayland`, `pipewire-pulse`, `playerctl`, `networkmanager`, `bluez-utils`, `power-profiles-daemon`, `brightnessctl`, `libnotify`, `otf-geist-mono-nerd` (build also needs `rust`, `pkgconf`, `gcc`, `wayland-protocols`).

## CLI Usage

```text
liquidbar [start|stop|restart|status|toggle-bar|show-bar|stack-bar|hide-bar|
           toggle-center|show-center|hide-center|toggle-overflow|
           show-notifications|show-wifi|show-bt|show-battery|show-audio|
           show-display|pin|reload-css|test-notif]
```
