#!/usr/bin/env bash
set -euo pipefail

REPO="polychroms/liquidbar"
REPO_URL="https://github.com/${REPO}.git"
RELEASE_URL="https://github.com/${REPO}/releases/latest/download/liquidbar-linux-x86_64.tar.gz"

BIN_DIR="$HOME/.local/bin"
CONF_DIR="$HOME/.config/liquidbar"
SYSTEMD_DIR="$HOME/.config/systemd/user"
AUTOSTART_DIR="$HOME/.config/autostart"
APPS_DIR="$HOME/.local/share/applications"

SKIP_DEPS=0
FROM_SOURCE=0
HIDE_COSMIC_PANEL=0
UNINSTALL=0

usage() {
    cat <<'EOF'
Usage: ./install.sh [OPTIONS]

Options:
  --from-source         Clone (if needed) and build with Cargo instead of downloading release tarball
  --skip-deps           Skip package installation via pacman
  --hide-cosmic-panel   Hide default COSMIC panel (backs up ~/.config/cosmic/com.system76.CosmicPanel/v1/entries)
  --uninstall           Stop service and remove installed binaries, unit, and desktop entries
  -h, --help            Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --from-source) FROM_SOURCE=1 ;;
        --skip-deps) SKIP_DEPS=1 ;;
        --hide-cosmic-panel) HIDE_COSMIC_PANEL=1 ;;
        --uninstall) UNINSTALL=1 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done

if [ "$UNINSTALL" -eq 1 ]; then
    systemctl --user disable --now liquidbar.service 2>/dev/null || true
    rm -f "$BIN_DIR/liquidbar-daemon" "$BIN_DIR/liquidbar"
    rm -f "$SYSTEMD_DIR/liquidbar.service"
    rm -f "$AUTOSTART_DIR/liquidbar.desktop" "$APPS_DIR/liquidbar.desktop"
    systemctl --user daemon-reload 2>/dev/null || true
    echo "LiquidBar removed (kept $CONF_DIR)."
    exit 0
fi

install_deps() {
    local need_build="$1"
    local pkgs=(
        gtk3 gtk-layer-shell wayland pipewire-pulse playerctl
        networkmanager bluez-utils power-profiles-daemon
        brightnessctl libnotify otf-geist-mono-nerd
    )
    if [ "$need_build" -eq 1 ]; then
        pkgs+=(rust pkgconf gcc wayland-protocols)
    fi

    if command -v pacman >/dev/null 2>&1; then
        local missing=()
        for p in "${pkgs[@]}"; do
            pacman -Qi "$p" >/dev/null 2>&1 || missing+=("$p")
        done
        if [ "${#missing[@]}" -gt 0 ]; then
            echo "Installing missing packages: ${missing[*]}"
            sudo pacman -S --needed --noconfirm "${missing[@]}"
        fi
    else
        echo "Non-Arch distro detected; ensure these packages exist: ${pkgs[*]}" >&2
    fi
}

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd -P || pwd -P)"
TMP_DIR=""
trap '[ -n "$TMP_DIR" ] && rm -rf "$TMP_DIR"' EXIT

SRC_ROOT=""
DAEMON_BIN=""
CLI_BIN=""
CSS_FILE=""

if [ -f "$SCRIPT_DIR/Cargo.toml" ] && { [ "$FROM_SOURCE" -eq 1 ] || [ ! -f "$SCRIPT_DIR/liquidbar-daemon" ]; }; then
    SRC_ROOT="$SCRIPT_DIR"
    [ "$SKIP_DEPS" -eq 0 ] && install_deps 1
    echo "Building LiquidBar release binary..."
    cargo build --release --manifest-path "$SRC_ROOT/Cargo.toml"
    DAEMON_BIN="$SRC_ROOT/target/release/liquidbar"
    CLI_BIN="$SRC_ROOT/bin/liquidbar"
    CSS_FILE="$SRC_ROOT/style.css"
elif [ "$FROM_SOURCE" -eq 0 ] && [ -f "$SCRIPT_DIR/liquidbar-daemon" ] && [ -f "$SCRIPT_DIR/style.css" ]; then
    [ "$SKIP_DEPS" -eq 0 ] && install_deps 0
    DAEMON_BIN="$SCRIPT_DIR/liquidbar-daemon"
    CLI_BIN="$SCRIPT_DIR/bin/liquidbar"
    [ -f "$CLI_BIN" ] || CLI_BIN="$SCRIPT_DIR/liquidbar"
    CSS_FILE="$SCRIPT_DIR/style.css"
elif [ "$FROM_SOURCE" -eq 1 ]; then
    [ "$SKIP_DEPS" -eq 0 ] && install_deps 1
    TMP_DIR="$(mktemp -d)"
    git clone --depth 1 "$REPO_URL" "$TMP_DIR/repo"
    cargo build --release --manifest-path "$TMP_DIR/repo/Cargo.toml"
    DAEMON_BIN="$TMP_DIR/repo/target/release/liquidbar"
    CLI_BIN="$TMP_DIR/repo/bin/liquidbar"
    CSS_FILE="$TMP_DIR/repo/style.css"
else
    [ "$SKIP_DEPS" -eq 0 ] && install_deps 0
    TMP_DIR="$(mktemp -d)"
    echo "Downloading prebuilt LiquidBar release..."
    curl -fsSL "$RELEASE_URL" -o "$TMP_DIR/liquidbar.tar.gz"
    tar -xzf "$TMP_DIR/liquidbar.tar.gz" -C "$TMP_DIR"
    DAEMON_BIN="$(find "$TMP_DIR" -maxdepth 3 -name liquidbar-daemon -type f | head -n1)"
    CLI_BIN="$(find "$TMP_DIR" -maxdepth 3 -name liquidbar -type f | head -n1)"
    CSS_FILE="$(find "$TMP_DIR" -maxdepth 3 -name style.css -type f | head -n1)"
    [ -n "$DAEMON_BIN" ] && [ -n "$CLI_BIN" ] && [ -n "$CSS_FILE" ] || {
        echo "Release archive missing required files" >&2
        exit 1
    }
fi

mkdir -p "$BIN_DIR" "$CONF_DIR" "$SYSTEMD_DIR" "$AUTOSTART_DIR" "$APPS_DIR"
install -Dm755 "$DAEMON_BIN" "$BIN_DIR/liquidbar-daemon"
install -Dm755 "$CLI_BIN" "$BIN_DIR/liquidbar"

if [ ! "$CSS_FILE" -ef "$CONF_DIR/style.css" ]; then
    if [ -f "$CONF_DIR/style.css" ]; then
        cp -f "$CONF_DIR/style.css" "$CONF_DIR/style.css.bak"
    fi
    install -Dm644 "$CSS_FILE" "$CONF_DIR/style.css"
fi

cat >"$SYSTEMD_DIR/liquidbar.service" <<EOF
[Unit]
Description=LiquidBar Liquid-Glass Right Dock & Control Center
PartOf=graphical-session.target
After=graphical-session.target

[Service]
Type=simple
ExecStart=${BIN_DIR}/liquidbar-daemon
KillMode=process
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
EOF

cat >"$AUTOSTART_DIR/liquidbar.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=LiquidBar
Comment=Liquid-glass auto-hide right dock and Control & Notification Center
Exec=${BIN_DIR}/liquidbar start
X-GNOME-Autostart-enabled=true
OnlyShowIn=COSMIC;Hyprland;sway;niri;
EOF

cat >"$APPS_DIR/liquidbar.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=LiquidBar Control Center
Comment=Open LiquidBar floating glass dock and quick settings
Exec=${BIN_DIR}/liquidbar toggle-center
Icon=preferences-system-notifications
Terminal=false
Categories=Utility;System;
EOF

if [ "$HIDE_COSMIC_PANEL" -eq 1 ]; then
    entries="$HOME/.config/cosmic/com.system76.CosmicPanel/v1/entries"
    mkdir -p "$(dirname "$entries")"
    [ -f "$entries" ] && cp -f "$entries" "${entries}.bak"
    printf '[]\n' >"$entries"
fi

if [ -n "${WAYLAND_DISPLAY:-}" ]; then
    "$BIN_DIR/liquidbar-daemon" --self-check
fi

systemctl --user daemon-reload
systemctl --user enable --now liquidbar.service
systemctl --user restart liquidbar.service

echo "LiquidBar installed and running."
echo "Add ${BIN_DIR} to PATH if missing, or bind keys to 'liquidbar toggle-center' / 'liquidbar toggle-bar'."
